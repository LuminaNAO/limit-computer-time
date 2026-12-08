//! End to end: "Stop service now" and "Start service now" from the menu, in a
//! temporary HOME, with decoy processes that must never be signalled.
//!
//! v7 crashed a whole Plasma session from "Stop service now": it read
//! `~/.config/lct/overlay.pid`, saw with `kill -0` that the pid existed and
//! sent it SIGTERM. The file outlives logout and reboot, so after a new login
//! the pid can be the compositor's. It also ran `pkill -x timer-overlay` and
//! `pgrep -x lct` + `kill` on anything of the user's with those names.
//!
//! Here a v7 install is set up with a stale `overlay.pid` that points at a
//! decoy named `kwin_wayland`, next to decoys named `plasmashell`,
//! `timer-overlay` and `lct` (copies of `sleep`) and a real `lct` daemon
//! started by hand. `systemctl` is a stand-in on PATH that only logs its
//! arguments, so nothing reaches the user manager of the machine running the
//! test. Every decoy is a child of this test.

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use common::Pty;

const TUI: &str = env!("CARGO_BIN_EXE_limit-computer-time-tui");

/// Logs `$*` and answers `is-active` with "inactive" (exit 3).
const FAKE_SYSTEMCTL: &str = "#!/bin/sh\n\
echo \"$*\" >> \"$FAKE_SYSTEMCTL_LOG\"\n\
[ \"$2\" = is-active ] && exit 3\n\
exit 0\n";

struct Home {
    dir: PathBuf,
    children: Vec<(String, Child)>,
}

impl Home {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("lct-service-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["home/.config/lct", "bin", "empty-path", "decoys"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let systemctl = dir.join("bin/systemctl");
        fs::write(&systemctl, FAKE_SYSTEMCTL).unwrap();
        fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            dir,
            children: Vec::new(),
        }
    }

    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn file(&self, rel: &str) -> PathBuf {
        self.home().join(rel)
    }

    fn write(&self, rel: &str, content: &str) {
        let path = self.file(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn systemctl_calls(&self) -> Vec<String> {
        fs::read_to_string(self.dir.join("systemctl.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// A copy of `sleep` named `name`, started by this test.
    fn decoy(&mut self, name: &str) -> u32 {
        let bin = self.dir.join("decoys").join(name);
        fs::copy("/usr/bin/sleep", &bin).unwrap();
        let child = spawn_retrying(Command::new(&bin).arg("600").stdin(Stdio::null()));
        let pid = child.id();
        wait_for(&format!("decoy {name}"), || {
            fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c.trim() == name)
        });
        self.children.push((name.to_string(), child));
        pid
    }

    /// The real daemon, started by hand (not by systemd) in this HOME.
    fn start_daemon(&mut self) {
        let lct = Path::new(TUI).with_file_name("lct");
        assert!(
            lct.exists(),
            "{} is not built (cargo test --workspace builds it)",
            lct.display()
        );
        let child = Command::new(lct)
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", self.dir.join("empty-path"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        self.children.push(("lct daemon".to_string(), child));
        let state = self.file(".config/lct/state.json");
        wait_for("the daemon's state file", || state.exists());
    }

    fn menu(&self) -> Pty {
        let mut command = Command::new(TUI);
        command
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", self.dir.join("bin"))
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("FAKE_SYSTEMCTL_LOG", self.dir.join("systemctl.log"));
        Pty::spawn(command)
    }

    /// Every process this test started is still running.
    fn assert_all_alive(&mut self) {
        for (name, child) in &mut self.children {
            assert!(
                child.try_wait().unwrap().is_none(),
                "{name} (pid {}) was signalled",
                child.id()
            );
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        for (_, child) in &mut self.children {
            let _ = child.kill();
            let _ = child.wait();
        }
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A test thread forking at the moment another one still has its copy open
/// for writing makes exec fail with "text file busy" for a moment.
fn spawn_retrying(command: &mut Command) -> Child {
    for _ in 0..50 {
        match command.spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                thread::sleep(Duration::from_millis(20))
            }
            result => return result.unwrap(),
        }
    }
    panic!("the decoy stayed busy");
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out waiting for {what}"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

const V7_SERVICE: &str = "[Unit]\nDescription=Limit Computer Time\nAfter=graphical-session.target\n\n\
[Service]\nExecStart=/usr/bin/lct\nRestart=on-failure\nRestartSec=5\n\n[Install]\nWantedBy=default.target\n";

#[test]
fn stop_service_never_signals_a_stale_pid_or_a_process_by_name() {
    let mut home = Home::new("stop");
    let compositor = home.decoy("kwin_wayland");
    home.decoy("plasmashell");
    home.decoy("timer-overlay");
    home.decoy("lct");
    home.start_daemon();

    // A v7 install, after a re-login: the overlay pid file now names the
    // "compositor".
    home.write(".config/systemd/user/lct.service", V7_SERVICE);
    home.write(
        ".config/autostart/lct-overlay.desktop",
        "[Desktop Entry]\nType=Application\n",
    );
    home.write(".config/lct/overlay.pid", &compositor.to_string());

    let mut pty = home.menu();
    // The v7 install is moved to the v8 units without starting anything.
    pty.expect("the overlay is now lct-overlay.service");
    assert!(!home.file(".config/lct/overlay.pid").exists());
    assert!(!home.file(".config/autostart/lct-overlay.desktop").exists());
    let overlay_unit =
        fs::read_to_string(home.file(".config/systemd/user/lct-overlay.service")).unwrap();
    assert!(
        overlay_unit.contains("PartOf=lct.service"),
        "{overlay_unit}"
    );

    pty.expect("Status: Service (running)");
    pty.expect("Choose an option");
    pty.send("Stop service");
    pty.send("\r");
    // The hand-started daemon is reported, not killed.
    pty.expect("an lct daemon is still running, started outside the service");
    pty.expect("Choose an option");
    pty.send("\x1b");
    pty.expect("Goodbye!");
    let (code, out) = pty.wait();
    assert_eq!(code, 0, "{out}");

    thread::sleep(Duration::from_millis(300));
    home.assert_all_alive();
    assert_eq!(
        home.systemctl_calls(),
        [
            "--user stop app-lct\\x2doverlay@autostart.service",
            "--user daemon-reload",
            "--user enable lct-overlay.service",
            "--user is-active --quiet lct.service",
            "--user stop lct.service lct-overlay.service",
        ]
    );
}

#[test]
fn start_service_installs_both_units_and_starts_them_through_systemd() {
    let mut home = Home::new("start");
    home.decoy("timer-overlay");
    home.decoy("lct");

    let mut pty = home.menu();
    pty.expect("Status: Service (stopped)");
    pty.expect("Choose an option");
    pty.send("Start service");
    pty.send("\r");
    pty.expect("It starts with the next graphical login.");
    pty.expect("Service started.");
    pty.expect("Choose an option");
    pty.send("\x1b");
    pty.expect("Goodbye!");
    assert_eq!(pty.wait().0, 0);

    home.assert_all_alive();
    assert_eq!(
        home.systemctl_calls(),
        [
            "--user daemon-reload",
            "--user enable lct.service",
            "--user enable lct-overlay.service",
            "--user start lct.service",
            "--user start lct-overlay.service",
            "--user is-active --quiet lct-overlay.service",
        ]
    );
    let bin_dir = Path::new(TUI).parent().unwrap().display().to_string();
    let daemon = fs::read_to_string(home.file(".config/systemd/user/lct.service")).unwrap();
    assert!(
        daemon.contains(&format!("ExecStart={bin_dir}/lct\n")),
        "{daemon}"
    );
    let overlay =
        fs::read_to_string(home.file(".config/systemd/user/lct-overlay.service")).unwrap();
    assert!(
        overlay.contains(&format!("ExecStart={bin_dir}/timer-overlay --state-file ")),
        "{overlay}"
    );
    assert!(!home.file(".config/lct/overlay.pid").exists());
    assert!(!home.file(".config/autostart").exists());
}
