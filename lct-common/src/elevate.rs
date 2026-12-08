//! Run one privileged step through `sudo` on the terminal.
//!
//! LCT never runs as root as a whole, and never asks for root for work on the
//! user's own files. An action that may need root (today only the YouTube
//! block, which writes browser policies under `/etc`) probes first:
//!
//! - already root, or every file it would write is writable: do it in-process;
//! - otherwise, with a terminal: make sure `sudo` is usable *before* anything
//!   is confirmed or changed (`sudo -n true` reuses a cached ticket, else
//!   `sudo -v` prompts once on the terminal), then run only the privileged
//!   step as `sudo -n -- <this exe> <internal flag>`;
//! - with no terminal: refuse, and say what to run instead.
//!
//! sudo owns its prompt: LCT never reads, stores or logs the sudo password.
//! No graphical prompt is ever used: `-A` is never passed, `SUDO_ASKPASS`,
//! `DISPLAY` and `WAYLAND_DISPLAY` are removed from sudo's environment, and
//! sudo is only started when standard input is a terminal. A secret the elevated step needs (the parent
//! password) goes over the child's standard input, never argv or the
//! environment; the elevated step checks it again itself.

use std::fmt;
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::password::{NEW_PASSWORD_ENV, PASSWORD_ENV};

/// Path of a stand-in for `sudo`. Tests only: it is honoured only together
/// with a test target (`LCT_POLICY_ROOT`), and with a test target the real
/// sudo is never used.
pub const SUDO_ENV: &str = "LCT_SUDO";
/// Exit code of an elevated step that refused because the password was wrong.
pub const EXIT_DENIED: i32 = 3;
/// Exit code of an elevated step that failed.
pub const EXIT_FAILED: i32 = 4;
/// Where sudo is looked for. A fixed list, not `PATH`, so a program called
/// `sudo` earlier on `PATH` is not handed the password.
const SUDO_PATHS: [&str; 3] = ["/usr/bin/sudo", "/bin/sudo", "/run/wrappers/bin/sudo"];
/// Longest secret read from standard input by an elevated step.
const MAX_SECRET: u64 = 4096;

/// How a root-needing change is done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Already root, or the target is writable: no sudo.
    Direct,
    /// Ask sudo on the terminal and run the privileged step elevated.
    Sudo,
    /// Needs root but there is no terminal for a sudo prompt.
    NoTerminal,
}

pub fn route(is_root: bool, writable: bool, terminal: bool) -> Route {
    if is_root || writable {
        Route::Direct
    } else if terminal {
        Route::Sudo
    } else {
        Route::NoTerminal
    }
}

/// Why a change that needs root cannot be done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// No terminal to ask for the sudo password on.
    NoTerminal,
    /// sudo said no: wrong password (usually three times), or this account
    /// may not use sudo. sudo prints which on the terminal.
    NotGranted,
    /// sudo cannot be used safely here; the reason is in the text.
    Unavailable(String),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refused::NoTerminal => f.write_str("there is no terminal to ask for the sudo password"),
            Refused::NotGranted => f.write_str(
                "sudo did not grant root (wrong password, or this account may not use sudo)",
            ),
            Refused::Unavailable(reason) => write!(f, "sudo cannot be used: {reason}"),
        }
    }
}

impl std::error::Error for Refused {}

/// The three things LCT asks of sudo. Abstracted so the decision logic can be
/// tested without sudo.
pub trait Sudo {
    /// A cached ticket is valid (`sudo -n true`); never prompts.
    fn cached(&mut self) -> bool;
    /// Prompt on the terminal (`sudo -v`); true when sudo granted a ticket.
    fn validate(&mut self) -> bool;
    /// Run this program elevated with one internal `flag`, `secret` (if any)
    /// on its standard input. Returns the exit code.
    ///
    /// Running this program's own file as root is no more than the account
    /// can already do: whoever can replace that file also controls the
    /// process that is about to start sudo.
    fn run(&mut self, flag: &'static str, secret: Option<&str>) -> io::Result<i32>;
}

/// The plan for one root-needing change.
pub enum Plan<S> {
    Direct,
    /// sudo is usable now; run the privileged step through it.
    Elevated(S),
}

/// Decide how to make a root-needing change and, when sudo is needed, make
/// sure it is usable before the caller confirms or changes anything. `make`
/// sets up sudo and is only called when sudo is needed.
pub fn plan<S: Sudo>(
    is_root: bool,
    writable: bool,
    terminal: bool,
    make: impl FnOnce() -> Result<S, String>,
) -> Result<Plan<S>, Refused> {
    match route(is_root, writable, terminal) {
        Route::Direct => Ok(Plan::Direct),
        Route::NoTerminal => Err(Refused::NoTerminal),
        Route::Sudo => {
            let mut sudo = make().map_err(Refused::Unavailable)?;
            ensure(&mut sudo)?;
            Ok(Plan::Elevated(sudo))
        }
    }
}

/// Reuse a cached sudo ticket, or prompt once on the terminal.
pub fn ensure(sudo: &mut dyn Sudo) -> Result<(), Refused> {
    if sudo.cached() || sudo.validate() {
        Ok(())
    } else {
        Err(Refused::NotGranted)
    }
}

/// The real sudo (or, for tests, the `LCT_SUDO` stand-in).
#[derive(Debug)]
pub struct SystemSudo {
    program: PathBuf,
    exe: PathBuf,
    prompt: String,
}

impl SystemSudo {
    /// `purpose` is shown in sudo's password prompt. `test_target` is true
    /// when the change goes to a test location (`LCT_POLICY_ROOT`): real
    /// sudo resets the environment, so the elevated step would write to the
    /// real location instead. Then only the `LCT_SUDO` stand-in is used.
    pub fn new(purpose: &str, test_target: bool) -> Result<Self, String> {
        let exe = own_exe()?;
        let test_sudo = std::env::var_os(SUDO_ENV).filter(|v| !v.is_empty()).map(PathBuf::from);
        let program = match choose_program(test_target, test_sudo)? {
            Some(stand_in) => {
                eprintln!("Note: using the test sudo stand-in {} ({SUDO_ENV}).", stand_in.display());
                stand_in
            }
            None => SUDO_PATHS
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
                .ok_or("sudo is not installed; run the command as root instead")?,
        };
        // sudo expands %-escapes in the prompt; keep the purpose literal.
        let purpose = purpose.replace('%', "%%");
        Ok(Self {
            program,
            exe,
            prompt: format!("[sudo] password for %p (LCT: {purpose}): "),
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        // No graphical helper: sudo falls back to an askpass program only
        // with one configured *and* a display, so both are taken away. And
        // no parent password in sudo's environment.
        command
            .env_remove("SUDO_ASKPASS")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove(PASSWORD_ENV)
            .env_remove(NEW_PASSWORD_ENV);
        command
    }
}

impl Sudo for SystemSudo {
    fn cached(&mut self) -> bool {
        self.command()
            .args(["-n", "true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    fn validate(&mut self) -> bool {
        // Inherits the terminal: sudo prints its own prompt and messages.
        self.command()
            .args(["-v", "-p", &self.prompt])
            .status()
            .is_ok_and(|s| s.success())
    }

    fn run(&mut self, flag: &'static str, secret: Option<&str>) -> io::Result<i32> {
        // The ticket was just checked, so normally there is no prompt. With
        // `timestamp_timeout=0` sudo asks again, on the terminal (not the
        // piped standard input), which is fine.
        let mut child = self
            .command()
            .args(["-p", &self.prompt, "--"])
            .arg(&self.exe)
            .arg(flag)
            .stdin(Stdio::piped())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            if let Some(secret) = secret {
                // The child does not read when it needs no password.
                let _ = stdin.write_all(secret.as_bytes()).and_then(|()| stdin.write_all(b"\n"));
            }
        }
        let status = child.wait()?;
        Ok(status.code().unwrap_or(EXIT_FAILED))
    }
}

/// Which sudo to use: `Some(stand-in)`, or `None` for the real sudo.
fn choose_program(test_target: bool, test_sudo: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    match (test_target, test_sudo) {
        (true, Some(path)) if path.is_absolute() => Ok(Some(path)),
        (true, Some(_)) => Err(format!("{SUDO_ENV} must be an absolute path")),
        (true, None) => Err(
            "LCT_POLICY_ROOT is a test setting and is not writable here; real sudo would drop \
             it and write to /etc. Make it writable, or unset it"
                .to_string(),
        ),
        (false, Some(_)) => Err(format!(
            "{SUDO_ENV} is a test setting and only works together with LCT_POLICY_ROOT; unset it"
        )),
        (false, None) => Ok(None),
    }
}

/// This program's absolute path, as the kernel sees it.
fn own_exe() -> Result<PathBuf, String> {
    let exe = std::fs::read_link("/proc/self/exe")
        .map_err(|e| format!("cannot find this program's path ({e})"))?;
    if exe.as_os_str().as_bytes().ends_with(b" (deleted)") || !exe.is_file() {
        return Err(format!(
            "{} was replaced on disk (an upgrade?); restart it and try again",
            exe.display()
        ));
    }
    Ok(exe)
}

/// The real user may write to (and, for a directory, enter) `path`.
pub fn can_write(path: &Path) -> bool {
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mode = if path.is_dir() { libc::W_OK | libc::X_OK } else { libc::W_OK };
    // SAFETY: c_path is a valid NUL-terminated string for the call.
    unsafe { libc::access(c_path.as_ptr(), mode) == 0 }
}

/// Standard input is a terminal a sudo prompt can use.
pub fn has_terminal() -> bool {
    io::stdin().is_terminal()
}

/// The secret an elevated step was handed: one line from standard input, or
/// a hidden prompt when standard input is a terminal (someone ran the
/// internal flag by hand). Empty when nothing was sent.
pub fn read_secret() -> String {
    if io::stdin().is_terminal() {
        return crate::password::read_hidden("Password: ").unwrap_or_default();
    }
    read_secret_from(io::stdin().lock())
}

fn read_secret_from(input: impl Read) -> String {
    let mut line = String::new();
    let _ = io::BufReader::new(input.take(MAX_SECRET)).read_line(&mut line);
    line.trim_end_matches(['\n', '\r']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sudo that records what was asked of it.
    #[derive(Default)]
    struct FakeSudo {
        ticket: bool,
        grant: bool,
        cached_calls: u32,
        prompts: u32,
        runs: Vec<(&'static str, Option<String>)>,
    }

    impl Sudo for FakeSudo {
        fn cached(&mut self) -> bool {
            self.cached_calls += 1;
            self.ticket
        }
        fn validate(&mut self) -> bool {
            self.prompts += 1;
            self.ticket = self.grant;
            self.grant
        }
        fn run(&mut self, flag: &'static str, secret: Option<&str>) -> io::Result<i32> {
            assert!(self.ticket, "ran without a ticket");
            self.runs.push((flag, secret.map(str::to_string)));
            Ok(0)
        }
    }

    fn never() -> Result<FakeSudo, String> {
        panic!("sudo must not be set up on this route")
    }

    #[test]
    fn route_table() {
        // (root, writable, terminal)
        assert_eq!(route(true, false, false), Route::Direct);
        assert_eq!(route(true, true, true), Route::Direct);
        assert_eq!(route(false, true, false), Route::Direct);
        assert_eq!(route(false, true, true), Route::Direct);
        assert_eq!(route(false, false, true), Route::Sudo);
        assert_eq!(route(false, false, false), Route::NoTerminal);
    }

    #[test]
    fn root_never_touches_sudo() {
        assert!(matches!(plan(true, false, false, never), Ok(Plan::Direct)));
        assert!(matches!(plan(true, false, true, never), Ok(Plan::Direct)));
    }

    #[test]
    fn writable_target_never_touches_sudo() {
        assert!(matches!(plan(false, true, true, never), Ok(Plan::Direct)));
        assert!(matches!(plan(false, true, false, never), Ok(Plan::Direct)));
    }

    #[test]
    fn no_terminal_refuses_without_starting_sudo() {
        assert_eq!(plan(false, false, false, never).err(), Some(Refused::NoTerminal));
    }

    #[test]
    fn not_writable_with_a_cached_ticket_does_not_prompt() {
        let fake = FakeSudo { ticket: true, ..Default::default() };
        let Ok(Plan::Elevated(mut sudo)) = plan(false, false, true, || Ok(fake)) else {
            panic!("expected sudo");
        };
        assert_eq!((sudo.cached_calls, sudo.prompts), (1, 0));
        sudo.run("--x", Some("pw")).unwrap();
        assert_eq!(sudo.runs, [("--x", Some("pw".to_string()))]);
    }

    #[test]
    fn not_writable_prompts_once_then_reuses_the_ticket() {
        let mut sudo = FakeSudo { grant: true, ..Default::default() };
        ensure(&mut sudo).unwrap();
        ensure(&mut sudo).unwrap();
        ensure(&mut sudo).unwrap();
        assert_eq!(sudo.prompts, 1, "one prompt per session while the ticket is valid");
    }

    #[test]
    fn sudo_refusal_is_reported_and_nothing_runs() {
        let fake = FakeSudo::default();
        assert_eq!(plan(false, false, true, || Ok(fake)).err(), Some(Refused::NotGranted));
    }

    #[test]
    fn sudo_that_cannot_be_set_up_is_reported() {
        let err = plan(false, false, true, || -> Result<FakeSudo, String> { Err("why".into()) });
        assert_eq!(err.err(), Some(Refused::Unavailable("why".into())));
    }

    #[test]
    fn the_test_stand_in_needs_a_test_target_and_vice_versa() {
        let fake = Some(PathBuf::from("/tmp/fake-sudo"));
        assert_eq!(choose_program(false, None), Ok(None));
        assert_eq!(choose_program(true, fake.clone()), Ok(fake.clone()));
        // A stand-in without a test target is refused, never used on /etc.
        assert!(choose_program(false, fake).is_err());
        // A test target is never handed to the real sudo.
        assert!(choose_program(true, None).is_err());
        assert!(choose_program(true, Some(PathBuf::from("fake-sudo"))).is_err());
    }

    #[test]
    fn secret_is_one_line_and_bounded() {
        assert_eq!(read_secret_from(&b"pw\nmore\n"[..]), "pw");
        assert_eq!(read_secret_from(&b"pw\r\n"[..]), "pw");
        assert_eq!(read_secret_from(&b""[..]), "");
        let long = vec![b'a'; 10_000];
        assert_eq!(read_secret_from(&long[..]).len() as u64, MAX_SECRET);
    }

    #[test]
    fn can_write_follows_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testutil::TempDir::new("elevate-write");
        assert!(can_write(dir.path()));
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let writable = can_write(&locked);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        // Root can write anywhere; everyone else is refused.
        assert_eq!(writable, crate::password::running_as_root());
    }
}
