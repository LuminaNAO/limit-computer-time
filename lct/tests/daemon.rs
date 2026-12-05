//! The real `lct` daemon in a temporary HOME. The environment is cleared and
//! PATH points at an empty directory, so it cannot lock or query the session.
//!
//! Having an integration test here also makes `cargo test` build the `lct`
//! binary, which `limit-computer-time-tui/tests/daemon_cli.rs` runs.

use std::fs;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

struct Home(PathBuf);

impl Home {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lct-daemon-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("empty-path")).unwrap();
        Self(path)
    }

    fn spawn(&self) -> Child {
        Command::new(env!("CARGO_BIN_EXE_lct"))
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", self.0.join("empty-path"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
    }

    fn state(&self) -> Option<serde_json::Value> {
        serde_json::from_str(&fs::read_to_string(self.0.join(".config/lct/state.json")).ok()?).ok()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn writes_state_takes_requests_and_runs_once() {
    let home = Home::new("basic");
    let mut daemon = home.spawn();

    let start = Instant::now();
    while home.state().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no state written"
        );
        thread::sleep(Duration::from_millis(50));
    }
    let state = home.state().unwrap();
    assert_eq!(state["extra_seconds"], 0);
    assert!(home.0.join(".config/lct/config.toml").exists());

    // A second daemon refuses to start.
    let second = home.spawn().wait_with_output().unwrap();
    assert!(!second.status.success());
    assert!(String::from_utf8_lossy(&second.stderr).contains("already running"));

    // A break request (no password needed) is applied and answered.
    let requests = home.0.join(".config/lct/requests");
    fs::create_dir_all(&requests).unwrap();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let request = format!(
        r#"{{"id":"b1","date":"{}","created_at":{now},"action":{{"kind":"break","minutes":2}}}}"#,
        state["date"].as_str().unwrap()
    );
    fs::write(requests.join("b1.json"), request).unwrap();
    let start = Instant::now();
    loop {
        let state = home.state().unwrap();
        let done = state["requests_done"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(outcome) = done.iter().find(|o| o["id"] == "b1") {
            assert_eq!(outcome["applied"], true, "{outcome}");
            assert_eq!(state["on_break"], true);
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "no answer: {state}"
        );
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(fs::read_dir(&requests).unwrap().count(), 0);

    daemon.kill().unwrap();
    daemon.wait().unwrap();
}
