//! End to end: the TUI's daemon commands (`--break`, `--cancel-break`,
//! `--add-minutes`, `--reset-today`, `--status`) against a real `lct` daemon
//! running in a temporary HOME.
//!
//! The environment is cleared and PATH points at an empty directory, so the
//! daemon finds no qdbus, loginctl or sound player: it cannot lock or query
//! the real session, and the screen always reads as unlocked. Its config,
//! state and requests all live under the temp HOME.
//!
//! The `lct` binary is the sibling of the TUI binary in the target directory.
//! `cargo test --workspace` builds it (lct has its own integration test). When
//! only this package is tested and it is missing, it is built once into a
//! separate target directory under `target/tmp`, because the cargo running
//! these tests holds the lock on the main one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const TUI: &str = env!("CARGO_BIN_EXE_limit-computer-time-tui");

fn lct_binary() -> PathBuf {
    static BINARY: OnceLock<PathBuf> = OnceLock::new();
    BINARY
        .get_or_init(|| {
            let sibling = Path::new(TUI).with_file_name("lct");
            if sibling.exists() {
                return sibling;
            }
            build_lct()
        })
        .clone()
}

/// `cargo build -p lct` into `target/tmp/lct-e2e`, same profile as this test.
fn build_lct() -> PathBuf {
    let profile_dir = Path::new(TUI).parent().unwrap();
    let release = profile_dir.file_name().is_some_and(|n| n == "release");
    let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("lct-e2e");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
    let mut command = Command::new(cargo);
    command
        .args(["build", "--quiet", "-p", "lct", "--target-dir"])
        .arg(&target_dir)
        .current_dir(env!("CARGO_MANIFEST_DIR"));
    if release {
        command.arg("--release");
    }
    let status = command.status().expect("failed to run cargo to build lct");
    assert!(
        status.success(),
        "building lct for the end-to-end test failed"
    );
    let built = target_dir
        .join(if release { "release" } else { "debug" })
        .join("lct");
    assert!(built.exists(), "{} was not built", built.display());
    built
}

struct Home {
    dir: PathBuf,
    daemon: Option<Child>,
}

impl Home {
    fn new(label: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("lct-tui-daemon-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("empty-path")).unwrap();
        Self { dir, daemon: None }
    }

    fn lct_dir(&self) -> PathBuf {
        self.dir.join(".config/lct")
    }

    fn command(&self, program: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("HOME", &self.dir)
            .env("PATH", self.dir.join("empty-path"))
            .stdin(Stdio::null());
        command
    }

    fn start_daemon(&mut self) {
        let child = self
            .command(&lct_binary())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.daemon = Some(child);
        let state = self.lct_dir().join("state.json");
        let start = Instant::now();
        while !state.exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "daemon did not start"
            );
            thread::sleep(Duration::from_millis(50));
        }
    }

    fn stop_daemon(&mut self) {
        if let Some(mut child) = self.daemon.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = self.command(Path::new(TUI));
        command.args(args);
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().unwrap()
    }

    fn set_password(&self, password: &str) {
        let out = self.run(&["--set-password", "--new-password", password], &[]);
        assert!(out.status.success(), "{}", stderr(&out));
    }

    fn state(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(self.lct_dir().join("state.json")).unwrap())
            .unwrap()
    }

    fn status(&self) -> Value {
        let out = self.run(&["--status", "--json"], &[]);
        assert!(out.status.success(), "{}", stderr(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    }

    /// Wait until the daemon has written a state matching `check`.
    fn wait_for(&self, what: &str, check: impl Fn(&Value) -> bool) -> Value {
        let start = Instant::now();
        loop {
            let state = self.state();
            if check(&state) {
                return state;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}: {state}"
            );
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn pending_requests(&self) -> usize {
        fs::read_dir(self.lct_dir().join("requests"))
            .map(|d| d.count())
            .unwrap_or(0)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.stop_daemon();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", stdout(output)))
}

fn u(value: &Value, key: &str) -> u64 {
    value[key]
        .as_u64()
        .unwrap_or_else(|| panic!("{key} missing in {value}"))
}

const BUDGET: u64 = 5 * 3600;

#[test]
fn break_cancel_add_and_reset_through_the_daemon() {
    let mut home = Home::new("flow");
    home.start_daemon();
    home.set_password("pw");

    let status = home.status();
    assert_eq!(status["daemon_running"], true);
    assert_eq!(u(&status, "daily_budget_seconds"), BUDGET);
    assert_eq!(u(&status, "extra_seconds"), 0);
    assert_eq!(status["on_break"], false);

    // Add minutes: refused without, and with a wrong, password.
    let out = home.run(&["--add-minutes", "30"], &[]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("LCT_PASSWORD"), "{}", stderr(&out));
    let out = home.run(&["--add-minutes", "30", "--password", "bad"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("wrong password"));
    let out = home.run(&["--add-minutes", "30"], &[("LCT_PASSWORD", "bad")]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(u(&home.state(), "extra_seconds"), 0);
    assert_eq!(
        home.pending_requests(),
        0,
        "a refused command leaves no request behind"
    );

    let out = home.run(&["--add-minutes", "30", "--password", "pw", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["applied"], true);
    let state = home.state();
    assert_eq!(u(&state, "extra_seconds"), 1800);
    assert!(u(&state, "remaining_seconds") > BUDGET, "{state}");
    assert_eq!(
        u(&state, "daily_budget_seconds"),
        BUDGET,
        "the configured limit is untouched"
    );
    let config = fs::read_to_string(home.lct_dir().join("config.toml")).unwrap();
    assert!(config.contains("daily_hours = 5"), "{config}");

    // Cancel with no break running: the daemon says so, exit 2.
    let out = home.run(&["--cancel-break", "--password", "pw"], &[]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("No break is running"),
        "{}",
        stderr(&out)
    );

    // A break needs no password.
    let out = home.run(&["--break", "10", "--json"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["applied"], true);
    let state = home.state();
    assert_eq!(state["on_break"], true);
    assert!(u(&state, "break_remaining_seconds") > 500);
    let line = stdout(&home.run(&["--status"], &[]));
    assert!(line.contains("on break"), "{line}");

    // Cancelling it does.
    let out = home.run(&["--cancel-break"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(home.state()["on_break"], true);
    let out = home.run(&["--cancel-break", "--json"], &[("LCT_PASSWORD", "pw")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(json(&out)["applied"], true);
    assert_eq!(home.state()["on_break"], false);

    // Reset today: used time back to 0, extra time dropped.
    let out = home.run(&["--reset-today", "--password", "nope"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(u(&home.state(), "extra_seconds"), 1800);
    let out = home.run(&["--reset-today", "--password=pw"], &[]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).contains("usage reset"), "{}", stdout(&out));
    let status = home.status();
    assert_eq!(u(&status, "extra_seconds"), 0);
    assert!(u(&status, "used_seconds") <= 3, "{status}");
    assert_eq!(status["expired"], false);
}

#[test]
fn hand_written_request_without_the_password_is_refused() {
    let mut home = Home::new("forged");
    home.start_daemon();
    home.set_password("pw");

    let requests = home.lct_dir().join("requests");
    fs::create_dir_all(&requests).unwrap();
    let today = home.state()["date"].as_str().unwrap().to_string();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let forged = format!(
        r#"{{"id":"forged","date":"{today}","created_at":{now},"action":{{"kind":"add_minutes","minutes":600}},"password":"guess"}}"#
    );
    fs::write(requests.join("forged.json"), forged).unwrap();

    let state = home.wait_for("the forged request to be handled", |s| {
        s["requests_done"]
            .as_array()
            .is_some_and(|done| done.iter().any(|o| o["id"] == "forged"))
    });
    let outcome = state["requests_done"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["id"] == "forged")
        .unwrap()
        .clone();
    assert_eq!(outcome["applied"], false, "{outcome}");
    assert_eq!(u(&state, "extra_seconds"), 0);
}

#[test]
fn extra_time_after_expiry_ends_enforcement() {
    let mut home = Home::new("expiry");
    // A state from earlier today with 2 seconds left, so the daemon expires
    // it almost at once.
    let today = {
        let out = home.run(&["--status", "--json"], &[]);
        assert_eq!(json(&out)["daemon_running"], false);
        // Ask the daemon's own clock: start it once to get today's date.
        home.start_daemon();
        let date = home.state()["date"].as_str().unwrap().to_string();
        home.stop_daemon();
        date
    };
    let state = format!(
        r#"{{"date":"{today}","daily_budget_seconds":{BUDGET},"remaining_seconds":2,"message":"running"}}"#
    );
    fs::write(home.lct_dir().join("state.json"), state).unwrap();
    home.start_daemon();
    home.set_password("pw");
    home.wait_for("expiry", |s| s["expired"] == true);

    let line = stdout(&home.run(&["--status"], &[]));
    assert!(line.contains("time expired"), "{line}");

    let out = home.run(&["--add-minutes", "15"], &[("LCT_PASSWORD", "pw")]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let status = home.status();
    assert_eq!(status["expired"], false, "{status}");
    assert_eq!(u(&status, "extra_seconds"), 900);
    let remaining = u(&status, "remaining_seconds");
    assert!((890..=900).contains(&remaining), "{status}");
}

#[test]
fn no_daemon_means_nothing_changes() {
    let mut home = Home::new("nodaemon");
    // Never started: refused at once.
    let out = home.run(&["--add-minutes", "30"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("not running"), "{}", stderr(&out));
    let out = home.run(&["--status", "--json"], &[]);
    assert_eq!(json(&out)["daemon_running"], false);

    // Stopped a moment ago (state still looks fresh): the request times out
    // and is withdrawn, so it cannot be applied later.
    home.start_daemon();
    home.stop_daemon();
    let out = home.run(&["--cancel-break"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("withdrawn"), "{}", stderr(&out));
    assert_eq!(home.pending_requests(), 0);
}
