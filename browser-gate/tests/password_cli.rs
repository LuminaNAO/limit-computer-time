//! The password gate on the browser-gate CLI, run against the built binary
//! in a temporary HOME. PATH is emptied so no browser is closed and no menu
//! cache is rebuilt on the host.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Home(PathBuf);

impl Home {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "lct-bg-cli-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("empty-path")).unwrap();
        Self(path)
    }

    fn set_password(&self, password: &str) {
        let file = self.0.join(".config/lct/password");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, password).unwrap();
    }

    fn gate_state(&self) -> Option<String> {
        fs::read_to_string(self.0.join(".config/browser-gate/state"))
            .ok()
            .map(|s| s.trim().to_string())
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_browser-gate"));
        command
            .args(args)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", self.0.join("empty-path"))
            .stdin(Stdio::null());
        for (key, value) in env {
            command.env(key, value);
        }
        command.output().unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn resume_and_toggle_need_the_password() {
    let home = Home::new("gated");
    home.set_password("pw");

    for args in [
        vec!["on"],
        vec!["enable"],
        vec!["allow"],
        vec!["toggle"],
        vec!["on", "--password", "wrong"],
        vec!["on", "--browser", "firefox"],
    ] {
        let out = home.run(&args, &[]);
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert!(stderr(&out).contains("password"), "{args:?}: {}", stderr(&out));
        assert_eq!(home.gate_state(), None, "{args:?} must not touch the gate");
    }

    let out = home.run(&["on"], &[("LCT_PASSWORD", "wrong")]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(home.gate_state(), None);

    let out = home.run(&["on", "--password", "pw"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(home.gate_state().as_deref(), Some("on"));

    let out = home.run(&["on", "--password=pw"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = home.run(&["on"], &[("LCT_PASSWORD", "pw")]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn status_stays_open() {
    let home = Home::new("status");
    home.set_password("pw");
    let out = home.run(&["status"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(String::from_utf8_lossy(&out.stdout).contains("browser-gate status"));
}

#[test]
fn without_a_password_nothing_is_asked() {
    let home = Home::new("open");
    let out = home.run(&["on"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(home.gate_state().as_deref(), Some("on"));
}
