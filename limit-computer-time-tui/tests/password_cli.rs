//! End-to-end checks of the password flags, run against the built binary in a
//! temporary HOME. PATH is emptied so nothing on the host can be started.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

struct Home(PathBuf);

impl Home {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "lct-tui-cli-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("empty-path")).unwrap();
        Self(path)
    }

    fn password_file(&self) -> PathBuf {
        self.0.join(".config/lct/password")
    }

    fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_limit-computer-time-tui"));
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

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn set_change_and_unset_without_a_terminal() {
    let home = Home::new("set");

    let out = home.run(&["--set-password", "--new-password", "first"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(home.password_file()).unwrap(), "first");
    assert_eq!(mode(&home.password_file()), 0o600);

    // Changing needs the current password.
    let out = home.run(&["--set-password", "--new-password", "second"], &[]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("--password"), "{}", stderr(&out));
    let out = home.run(
        &["--set-password", "--password", "wrong", "--new-password", "second"],
        &[],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("wrong password"));
    assert_eq!(fs::read_to_string(home.password_file()).unwrap(), "first");

    let out = home.run(
        &["--set-password", "--password=first", "--new-password=second"],
        &[],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(home.password_file()).unwrap(), "second");

    // The new password can come from the environment too.
    let out = home.run(
        &["--set-password"],
        &[("LCT_PASSWORD", "second"), ("LCT_NEW_PASSWORD", "third")],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fs::read_to_string(home.password_file()).unwrap(), "third");

    let out = home.run(&["--unset-password", "--password", "nope"], &[]);
    assert!(!out.status.success());
    assert!(home.password_file().exists());

    let out = home.run(&["--unset-password"], &[("LCT_PASSWORD", "third")]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!home.password_file().exists());

    let out = home.run(&["--unset-password"], &[]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("No password is set"));
}

#[test]
fn menu_is_refused_with_a_wrong_password() {
    let home = Home::new("menu");
    let out = home.run(&["--set-password", "--new-password", "pw"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = home.run(&["--password", "bad"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("wrong password"));
    // Refused before any menu output.
    assert!(!String::from_utf8_lossy(&out.stdout).contains("Configuration"));

    let out = home.run(&[], &[("LCT_PASSWORD", "bad")]);
    assert_eq!(out.status.code(), Some(1));

    // No terminal and no password given: says how to pass it.
    let out = home.run(&[], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("LCT_PASSWORD"), "{}", stderr(&out));
}

#[test]
fn empty_new_password_is_rejected() {
    let home = Home::new("empty");
    let out = home.run(&["--set-password", "--new-password", ""], &[]);
    assert!(!out.status.success());
    assert!(!home.password_file().exists());
}

#[test]
fn youtube_block_and_gated_unblock_on_a_temp_policy_root() {
    let home = Home::new("youtube");
    let root = home.0.join("policy-root");
    let root_str = root.to_str().unwrap().to_string();
    let policy = [("LCT_POLICY_ROOT", root_str.as_str())];
    let firefox = root.join("etc/firefox/policies/policies.json");
    fs::create_dir_all(firefox.parent().unwrap()).unwrap();
    fs::write(&firefox, r#"{"policies":{"DisableTelemetry":true}}"#).unwrap();

    let out = home.run(&["--youtube-status"], &policy);
    assert!(String::from_utf8_lossy(&out.stdout).contains("not blocked"));

    // Blocking only tightens, so it needs no password.
    let out = home.run(&["--set-password", "--new-password", "pw"], &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = home.run(&["--block-youtube"], &policy);
    assert!(out.status.success(), "{}", stderr(&out));
    let merged = fs::read_to_string(&firefox).unwrap();
    assert!(merged.contains("DisableTelemetry"), "{merged}");
    assert!(merged.contains("*://*.youtube.com/*"), "{merged}");
    assert!(root
        .join("etc/chromium/policies/managed/lct-youtube.json")
        .exists());
    let brave = root.join("etc/brave/policies/managed/lct-youtube.json");
    assert!(fs::read_to_string(&brave).unwrap().contains("youtube.com"));
    let out = home.run(&["--youtube-status"], &policy);
    assert!(String::from_utf8_lossy(&out.stdout).contains("YouTube: blocked"));

    let out = home.run(&["--unblock-youtube"], &policy);
    assert_eq!(out.status.code(), Some(1));
    let out = home.run(&["--unblock-youtube", "--password", "bad"], &policy);
    assert_eq!(out.status.code(), Some(1));
    assert!(fs::read_to_string(&firefox).unwrap().contains("youtube"));

    let out = home.run(&["--unblock-youtube", "--password", "pw"], &policy);
    assert!(out.status.success(), "{}", stderr(&out));
    let restored = fs::read_to_string(&firefox).unwrap();
    assert!(!restored.contains("youtube"), "{restored}");
    assert!(restored.contains("DisableTelemetry"));
    assert!(!root
        .join("etc/chromium/policies/managed/lct-youtube.json")
        .exists());
    assert!(!brave.exists());
}

/// Brave counts for the status only when it is installed (under the test
/// root here): a block from before Brave was added is still "blocked" on a
/// machine without Brave, and "partly blocked" once Brave is there.
#[test]
fn youtube_status_counts_brave_only_when_installed() {
    let home = Home::new("youtube-brave");
    let root = home.0.join("policy-root");
    let root_str = root.to_str().unwrap().to_string();
    let policy = [("LCT_POLICY_ROOT", root_str.as_str())];
    let status = || String::from_utf8_lossy(&home.run(&["--youtube-status"], &policy).stdout).into_owned();
    let apps = root.join("usr/share/applications");
    fs::create_dir_all(&apps).unwrap();
    fs::write(apps.join("firefox.desktop"), "").unwrap();

    let out = home.run(&["--block-youtube"], &policy);
    assert!(out.status.success(), "{}", stderr(&out));
    // Take Brave's entry away, as if blocked by v6.
    let brave = root.join("etc/brave/policies/managed/lct-youtube.json");
    fs::remove_file(&brave).unwrap();
    assert!(status().contains("YouTube: blocked"), "{}", status());

    fs::write(apps.join("brave-browser.desktop"), "").unwrap();
    assert!(status().contains("YouTube: partly blocked"), "{}", status());
    let out = home.run(&["--block-youtube"], &policy);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(brave.exists());
    assert!(status().contains("YouTube: blocked"), "{}", status());
}

/// Without a terminal there is nowhere for sudo to ask: the command stops
/// with what to run instead (tests/sudo_cli.rs covers the terminal case).
#[test]
fn youtube_block_without_permission_or_terminal_says_what_to_run() {
    let home = Home::new("youtube-perm");
    let root = home.0.join("readonly-root");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o555)).unwrap();
    let out = home.run(&["--block-youtube"], &[("LCT_POLICY_ROOT", root.to_str().unwrap())]);
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("sudo limit-computer-time-tui --block-youtube"),
        "{}",
        stderr(&out)
    );
}

/// A config directory left root-owned (simulated: read-only) is never fixed
/// with sudo; the error says how to give it back.
#[test]
fn unwritable_config_dir_gets_a_chown_hint_not_sudo() {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let home = Home::new("chown-hint");
    let dir = home.0.join(".config/lct");
    fs::create_dir_all(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
    let out = home.run(&["--set-password", "--new-password", "pw"], &[("LCT_SUDO", "/nonexistent")]);
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("sudo chown -R"), "{}", stderr(&out));
    assert!(!home.password_file().exists());
}
