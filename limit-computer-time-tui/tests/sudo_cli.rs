//! End to end: YouTube block/unblock that needs root, from the menu and the
//! command line, through a fake sudo on a pseudo-terminal.
//!
//! Nothing here runs the real sudo or writes to `/etc`. The policy root is a
//! read-only temp directory (`LCT_POLICY_ROOT`), so the TUI takes the sudo
//! route; `LCT_SUDO` points it at `tests/fake-sudo.sh`, which prompts on the
//! terminal like sudo, makes the temp root writable only while the elevated
//! step runs, and logs argv and environment of itself and of that step. HOME
//! is a temp directory and PATH an empty one.

use std::fs;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const TUI: &str = env!("CARGO_BIN_EXE_limit-computer-time-tui");
const SUDO_PASSWORD: &str = "sudo-pw-7";
const LCT_PASSWORD: &str = "lct-secret-42";
const TIMEOUT: Duration = Duration::from_secs(20);

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

struct Setup {
    dir: PathBuf,
}

impl Setup {
    /// A temp HOME, a read-only policy root and a fake sudo. None when the
    /// tests run as root (root can write the "read-only" root directly).
    fn new(label: &str) -> Option<Self> {
        if is_root() {
            eprintln!("skipped: running as root");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("lct-sudo-test-{label}-{}", std::process::id()));
        if dir.exists() {
            make_writable(&dir);
            fs::remove_dir_all(&dir).unwrap();
        }
        for sub in ["home", "empty-path", "sudo", "policy"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        let fake = dir.join("fake-sudo");
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-sudo.sh"), &fake).unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("sudo/sudo-password"), SUDO_PASSWORD).unwrap();
        fs::set_permissions(dir.join("policy"), fs::Permissions::from_mode(0o555)).unwrap();
        Some(Self { dir })
    }

    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn policy(&self) -> PathBuf {
        self.dir.join("policy")
    }

    fn firefox(&self) -> PathBuf {
        self.policy().join("etc/firefox/policies/policies.json")
    }

    fn sudo_file(&self, name: &str) -> PathBuf {
        self.dir.join("sudo").join(name)
    }

    fn sudo_log(&self) -> String {
        fs::read_to_string(self.sudo_file("calls")).unwrap_or_default()
    }

    fn prompts(&self) -> usize {
        fs::read_to_string(self.sudo_file("prompts")).unwrap_or_default().lines().count()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(TUI);
        command
            .args(args)
            .env_clear()
            .env("HOME", self.home())
            .env("PATH", self.dir.join("empty-path"))
            .env("TERM", "dumb")
            .env("NO_COLOR", "1")
            .env("DISPLAY", ":99")
            .env("WAYLAND_DISPLAY", "wayland-99")
            .env("SUDO_ASKPASS", "/nonexistent/askpass")
            .env("LCT_POLICY_ROOT", self.policy())
            .env("LCT_SUDO", self.dir.join("fake-sudo"))
            .env("FAKE_SUDO_DIR", self.dir.join("sudo"));
        command
    }

    /// Run without a terminal (standard input is /dev/null).
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).stdin(Stdio::null()).output().unwrap()
    }

    fn set_password(&self) {
        let out = self.run(&["--set-password", "--new-password", LCT_PASSWORD]);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    fn blocked(&self) -> bool {
        fs::read_to_string(self.firefox()).is_ok_and(|t| t.contains("youtube"))
    }

    /// The parent password appears nowhere sudo or the elevated step could
    /// show it: their argv, their environment.
    fn assert_password_never_passed(&self) {
        let log = self.sudo_log();
        assert!(log.contains("child-cmdline:"), "no elevated step was logged:\n{log}");
        assert!(!log.contains(LCT_PASSWORD), "the parent password leaked:\n{log}");
        assert!(!log.contains(SUDO_PASSWORD), "the sudo password leaked:\n{log}");
        assert!(!log.contains("SUDO_ASKPASS"), "{log}");
        for line in log.lines().filter(|l| l.starts_with("env:")) {
            assert!(!line.contains(" DISPLAY=") && !line.contains("WAYLAND_DISPLAY="), "{line}");
        }
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        make_writable(&self.dir);
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn make_writable(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.is_dir() {
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o755));
            for entry in fs::read_dir(path).into_iter().flatten().flatten() {
                make_writable(&entry.path());
            }
        }
    }
}

fn make_read_only(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        for entry in fs::read_dir(path).unwrap().flatten() {
            make_read_only(&entry.path());
        }
        fs::set_permissions(path, fs::Permissions::from_mode(0o555)).unwrap();
    }
}

/// The TUI on a pseudo-terminal that is its controlling terminal, as over SSH.
struct Pty {
    child: Child,
    master: fs::File,
    output: Arc<Mutex<Vec<u8>>>,
    seen: usize,
}

impl Pty {
    fn spawn(mut command: Command) -> Self {
        let (mut master, mut slave) = (0, 0);
        let size = libc::winsize { ws_row: 60, ws_col: 160, ws_xpixel: 0, ws_ypixel: 0 };
        // SAFETY: openpty fills two fds; the null name and termios are allowed.
        let rc = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null(), &size)
        };
        assert_eq!(rc, 0, "openpty failed");
        // SAFETY: both fds were just opened and are owned here.
        let (master, slave) = unsafe { (fs::File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        command
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave);
        // SAFETY: only async-signal-safe calls between fork and exec.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        drop(command); // closes the parent's copies of the slave

        let output = Arc::new(Mutex::new(Vec::new()));
        let mut reader = master.try_clone().unwrap();
        let sink = output.clone();
        thread::spawn(move || {
            let mut buf = [0u8; 4096];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
                sink.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
        Self { child, master, output, seen: 0 }
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Wait for `needle` in the output after the last match.
    fn expect(&mut self, needle: &str) {
        let start = Instant::now();
        loop {
            let text = self.text();
            if let Some(pos) = text.get(self.seen..).and_then(|rest| rest.find(needle)) {
                self.seen += pos + needle.len();
                return;
            }
            if start.elapsed() > TIMEOUT {
                let _ = self.child.kill();
                panic!("timed out waiting for {needle:?}; output so far:\n{text}");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Everything printed since `mark`.
    fn since(&self, mark: usize) -> String {
        self.text().get(mark..).unwrap_or_default().to_string()
    }

    fn send(&mut self, input: &str) {
        // Let the program reach its read first, so keys are not merged.
        thread::sleep(Duration::from_millis(150));
        self.master.write_all(input.as_bytes()).unwrap();
        self.master.flush().unwrap();
    }

    fn wait(mut self) -> (i32, String) {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                thread::sleep(Duration::from_millis(100));
                return (status.code().unwrap_or(-1), self.text());
            }
            if start.elapsed() > TIMEOUT {
                let _ = self.child.kill();
                panic!("did not exit; output:\n{}", self.text());
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[test]
fn cli_block_from_a_terminal_prompts_for_sudo_and_runs_only_the_step() {
    let Some(setup) = Setup::new("cli-block") else { return };
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    pty.expect("needs root");
    pty.expect("[sudo] password for");
    pty.send("wrong\r");
    pty.expect("Sorry, try again.");
    pty.send(&format!("{SUDO_PASSWORD}\r"));
    pty.expect("YouTube is now blocked");
    let (code, out) = pty.wait();
    assert_eq!(code, 0, "{out}");
    assert!(setup.blocked());
    assert_eq!(setup.prompts(), 2);

    let log = setup.sudo_log();
    // The privileged step: this program by absolute path and one internal
    // flag, no shell, no GUI helper.
    let exe = fs::canonicalize(TUI).unwrap();
    assert!(
        log.contains(&format!("[--] [{}] [--elevated-block-youtube]\n", exe.display())),
        "{log}"
    );
    assert!(!log.contains("[-A]") && !log.contains("[sh]") && !log.contains("[-c]"), "{log}");
    // The policy root is read-only again: the step ran "as root", the TUI did not.
    assert!(fs::write(setup.policy().join("x"), "").is_err());

    // Already blocked: nothing to write, so sudo is not even asked.
    fs::remove_file(setup.sudo_file("ticket")).unwrap();
    let calls = setup.sudo_log();
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    pty.expect("YouTube is already blocked.");
    assert_eq!(pty.wait().0, 0);
    assert_eq!(setup.sudo_log(), calls);
}

#[test]
fn cli_unblock_checks_the_password_and_never_passes_it_on_argv_or_env() {
    let Some(setup) = Setup::new("cli-unblock") else { return };
    setup.set_password();
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    pty.expect("[sudo] password for");
    pty.send(&format!("{SUDO_PASSWORD}\r"));
    pty.expect("YouTube is now blocked");
    assert_eq!(pty.wait().0, 0);

    // The parent password first (hidden prompt), then sudo has a ticket.
    let mut pty = Pty::spawn(setup.command(&["--unblock-youtube"]));
    pty.expect("Password: ");
    pty.send("bad\r");
    pty.expect("Wrong password, try again.");
    pty.send(&format!("{LCT_PASSWORD}\r"));
    pty.expect("YouTube is now not blocked");
    let (code, out) = pty.wait();
    assert_eq!(code, 0, "{out}");
    assert!(!setup.blocked());
    assert_eq!(setup.prompts(), 1, "the sudo ticket was not reused");
    setup.assert_password_never_passed();

    // LCT_PASSWORD in the caller's environment is not handed to sudo either.
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    pty.expect("YouTube is now blocked");
    pty.wait();
    let mut command = setup.command(&["--unblock-youtube"]);
    command.env("LCT_PASSWORD", LCT_PASSWORD);
    let mut pty = Pty::spawn(command);
    pty.expect("YouTube is now not blocked");
    assert_eq!(pty.wait().0, 0);
    setup.assert_password_never_passed();
}

#[test]
fn cli_without_a_terminal_says_what_to_run_and_never_starts_sudo() {
    let Some(setup) = Setup::new("cli-notty") else { return };
    for flag in ["--block-youtube", "--unblock-youtube"] {
        if flag == "--unblock-youtube" {
            // Something to unblock, written while the root was writable.
            fs::set_permissions(setup.policy(), fs::Permissions::from_mode(0o755)).unwrap();
            assert!(setup.run(&["--block-youtube"]).status.success());
            make_read_only(&setup.policy());
        }
        let out = setup.run(&[flag]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{err}");
        assert!(err.contains("no terminal"), "{err}");
        assert!(err.contains(&format!("sudo limit-computer-time-tui {flag}")), "{err}");
        assert!(err.contains("ssh -t"), "{err}");
    }
    assert!(setup.sudo_log().is_empty(), "sudo was started:\n{}", setup.sudo_log());
    assert!(setup.blocked(), "the unblock went through");
}

#[test]
fn writable_policy_root_never_starts_sudo() {
    let Some(setup) = Setup::new("writable") else { return };
    setup.set_password();
    fs::set_permissions(setup.policy(), fs::Permissions::from_mode(0o755)).unwrap();
    let out = setup.run(&["--block-youtube"]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("YouTube is now blocked"));
    let out = setup.run(&["--unblock-youtube", "--password", LCT_PASSWORD]);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!setup.blocked());

    // And from a terminal.
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    pty.expect("YouTube is now blocked");
    let (code, out) = pty.wait();
    assert_eq!(code, 0);
    assert!(!out.contains("needs root") && !out.contains("[sudo]"), "{out}");
    assert!(setup.sudo_log().is_empty(), "{}", setup.sudo_log());
}

#[test]
fn sudo_refusal_is_explained_and_nothing_changes() {
    let Some(setup) = Setup::new("refused") else { return };
    // Wrong password three times.
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    for _ in 0..3 {
        pty.expect("[sudo] password for");
        pty.send("nope\r");
    }
    pty.expect("3 incorrect password attempts");
    pty.expect("Nothing changed");
    let (code, out) = pty.wait();
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("sudo limit-computer-time-tui --block-youtube"), "{out}");
    assert!(out.contains("YouTube is not blocked"), "{out}");

    // Not in sudoers.
    fs::write(setup.sudo_file("not-in-sudoers"), "").unwrap();
    let mut pty = Pty::spawn(setup.command(&["--block-youtube"]));
    pty.expect("is not in the sudoers file");
    pty.expect("Nothing changed");
    assert_eq!(pty.wait().0, 1);
    assert!(!setup.blocked());
    assert!(!setup.sudo_log().contains("child-cmdline"));
}

#[test]
fn menu_toggles_youtube_with_one_sudo_prompt_and_shows_the_real_state() {
    let Some(setup) = Setup::new("menu") else { return };
    setup.set_password();
    let mut pty = Pty::spawn(setup.command(&[]));
    pty.expect("Password: ");
    pty.send(&format!("{LCT_PASSWORD}\r"));
    pty.expect("YouTube: not blocked");
    pty.expect("Choose an option");
    pty.send("Browsers");
    pty.send("\r");
    pty.expect("Block/unblock YouTube (needs sudo)");

    // Block: sudo asks before the question, then only the step runs.
    pty.send("YouTube");
    pty.send("\r");
    pty.expect("YouTube is currently not blocked.");
    pty.expect("[sudo] password for");
    let mark = pty.seen;
    pty.send(&format!("{SUDO_PASSWORD}\r"));
    pty.expect("Block YouTube in Firefox, Chromium, Chrome and Brave?");
    assert!(!pty.since(0)[..mark].contains("Block YouTube in Firefox"), "asked before sudo");
    pty.send("y");
    pty.expect("YouTube is now blocked");
    assert!(setup.blocked());

    // Unblock from the same session: the ticket is reused, no second prompt.
    pty.expect("Block/unblock YouTube (needs sudo)");
    pty.send("YouTube");
    pty.send("\r");
    pty.expect("YouTube is currently blocked.");
    pty.expect("Unblock YouTube?");
    pty.send("y");
    pty.expect("YouTube is now not blocked");
    assert!(!setup.blocked());
    assert_eq!(setup.prompts(), 1);
    setup.assert_password_never_passed();

    // Back to the top: the settings show the real state.
    pty.expect("(Esc: back)");
    pty.send("\x1b");
    pty.expect("YouTube: not blocked");
    pty.expect("Choose an option");
    pty.send("\x1b");
    pty.expect("Goodbye!");
    assert_eq!(pty.wait().0, 0);
}

#[test]
fn menu_sudo_refusal_stays_on_screen_and_returns_to_the_menu() {
    let Some(setup) = Setup::new("menu-refused") else { return };
    fs::write(setup.sudo_file("not-in-sudoers"), "").unwrap();
    let mut pty = Pty::spawn(setup.command(&[]));
    pty.expect("Choose an option");
    pty.send("Browsers");
    pty.send("\r");
    pty.expect("(Esc: back)");
    pty.send("YouTube");
    pty.send("\r");
    pty.expect("is not in the sudoers file");
    pty.expect("Nothing changed");
    pty.expect("Press Enter to return to the menu.");
    let out = pty.text();
    assert!(!out.contains("Block YouTube in Firefox"), "asked although sudo was refused:\n{out}");
    pty.send("\r");
    pty.expect("Block/unblock YouTube (needs sudo)");
    pty.send("\x1b");
    pty.expect("YouTube: not blocked");
    pty.send("\x1b");
    pty.expect("Goodbye!");
    assert_eq!(pty.wait().0, 0);
}

/// The elevated step checks the parent password itself, read from standard
/// input; a wrong or missing one changes nothing.
#[test]
fn elevated_step_enforces_the_password_itself() {
    let Some(setup) = Setup::new("elevated") else { return };
    setup.set_password();
    fs::set_permissions(setup.policy(), fs::Permissions::from_mode(0o755)).unwrap();
    let out = setup.run(&["--block-youtube"]);
    assert!(out.status.success());

    let step = |input: Option<&str>| -> Output {
        let mut command = setup.command(&["--elevated-unblock-youtube"]);
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn().unwrap();
        let mut stdin = child.stdin.take().unwrap();
        if let Some(input) = input {
            stdin.write_all(input.as_bytes()).unwrap();
        }
        drop(stdin);
        child.wait_with_output().unwrap()
    };
    for bad in [None, Some("wrong\n"), Some("\n")] {
        let out = step(bad);
        assert_eq!(out.status.code(), Some(3), "{bad:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("wrong password"));
        assert!(setup.blocked(), "unblocked with {bad:?}");
    }
    // LCT_PASSWORD is ignored by the step: only standard input counts.
    let mut command = setup.command(&["--elevated-unblock-youtube"]);
    command.env("LCT_PASSWORD", LCT_PASSWORD).stdin(Stdio::null());
    assert_eq!(command.output().unwrap().status.code(), Some(3));
    assert!(setup.blocked());

    let out = step(Some(&format!("{LCT_PASSWORD}\n")));
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!setup.blocked());

    // The internal flags take no password argument.
    let out = setup.run(&["--elevated-unblock-youtube", "--password", LCT_PASSWORD]);
    assert_eq!(out.status.code(), Some(1));
}

/// With the test stand-in set but no test policy root, nothing is elevated:
/// the stand-in never touches the real /etc.
#[test]
fn test_sudo_without_a_test_root_is_refused() {
    let Some(setup) = Setup::new("no-root") else { return };
    if real_policy_dirs_writable() {
        eprintln!("skipped: /etc policy directories are writable here");
        return;
    }
    let mut command = setup.command(&["--block-youtube"]);
    command.env_remove("LCT_POLICY_ROOT");
    let mut pty = Pty::spawn(command);
    let (code, out) = pty_wait_if_needs_root(&mut pty);
    if let Some(code) = code {
        assert_eq!(code, 1, "{out}");
        assert!(out.contains("LCT_SUDO is a test setting"), "{out}");
    }
    assert!(setup.sudo_log().is_empty());
}

/// True when this account could write the real browser policy directories;
/// then the test above would write to `/etc` and is skipped.
fn real_policy_dirs_writable() -> bool {
    [
        "/etc/firefox/policies",
        "/etc/chromium/policies/managed",
        "/etc/opt/chrome/policies/managed",
        "/etc/brave/policies/managed",
    ]
        .iter()
        .any(|dir| {
            let nearest = Path::new(dir).ancestors().find(|p| p.exists()).unwrap();
            let c = std::ffi::CString::new(nearest.to_str().unwrap()).unwrap();
            // SAFETY: c is a valid NUL-terminated path.
            unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
        })
}

/// Returns the exit code when the run took the sudo route.
fn pty_wait_if_needs_root(pty: &mut Pty) -> (Option<i32>, String) {
    let start = Instant::now();
    while start.elapsed() < TIMEOUT {
        if let Some(status) = pty.child.try_wait().unwrap() {
            thread::sleep(Duration::from_millis(100));
            let out = pty.text();
            let took_sudo_route = out.contains("needs root");
            return (took_sudo_route.then(|| status.code().unwrap_or(-1)), out);
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = pty.child.kill();
    panic!("did not exit:\n{}", pty.text());
}
