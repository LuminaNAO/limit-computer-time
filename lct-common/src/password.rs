//! Plaintext parent password in `~/.config/lct/password` (mode 0600).
//!
//! The threat model is a young child at a terminal, so there is no hashing or
//! encryption: the password keeps the LCT tools from loosening limits, it does
//! not protect the file itself.

use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use crate::fsutil::write_atomic;

/// Environment variable read when `--password` is not given.
pub const PASSWORD_ENV: &str = "LCT_PASSWORD";
/// Environment variable for the new password in non-interactive `--set-password`.
pub const NEW_PASSWORD_ENV: &str = "LCT_NEW_PASSWORD";
pub const MAX_TRIES: u32 = 3;

/// The stored password, or None when no password is set. One trailing newline
/// is ignored so a hand-edited file still works. A file that exists but cannot
/// be read is an error, never "no password".
pub fn read(path: &Path) -> Result<Option<String>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(e).with_context(|| format!("cannot read the password file {}", path.display()))
        }
    };
    let value = raw
        .strip_suffix('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s))
        .unwrap_or(&raw);
    Ok((!value.is_empty()).then(|| value.to_string()))
}

/// True when a password is set. An unreadable file counts as set, so it
/// fails closed.
pub fn is_set(path: &Path) -> bool {
    !matches!(read(path), Ok(None))
}

pub fn validate_new(password: &str) -> Result<()> {
    if password.is_empty() {
        bail!("the password cannot be empty");
    }
    if password.contains(['\n', '\r']) {
        bail!("the password cannot contain a line break");
    }
    Ok(())
}

pub fn write(path: &Path, password: &str) -> Result<()> {
    validate_new(password)?;
    write_atomic(path, password.as_bytes(), 0o600)
}

pub fn remove(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e).with_context(|| format!("failed to remove {}", path.display())),
    }
}

/// Where a password typed by a person comes from. Abstracted so the retry
/// logic can be tested without a terminal.
pub trait Prompt {
    /// Ask once. Err means no interactive input is available.
    fn ask(&mut self, prompt: &str) -> Result<String>;
}

/// Hidden-input prompt on the controlling terminal.
pub struct TerminalPrompt;

impl Prompt for TerminalPrompt {
    fn ask(&mut self, prompt: &str) -> Result<String> {
        read_hidden(prompt)
    }
}

/// Proof that the password check passed, or that no password is set. Only
/// [`authorize`] makes one, so code that loosens limits can demand it by type.
/// It carries the password that was checked, so a request to the daemon can
/// show it again (the daemon checks loosening requests itself).
pub struct Authorized(Option<String>);

impl Authorized {
    /// The password that was checked; None when no password is set.
    pub fn password(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

impl std::fmt::Debug for Authorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Authorized(..)")
    }
}

/// Require the password when one is set; succeed straight away when none is.
///
/// `supplied` is the `--password` value. Without it, `LCT_PASSWORD` is used.
/// A supplied or environment password gets one check and no retries, so a
/// script fails fast. Otherwise the person is asked up to [`MAX_TRIES`] times.
pub fn authorize(
    path: &Path,
    supplied: Option<&str>,
    prompt: &mut dyn Prompt,
) -> Result<Authorized> {
    let Some(expected) = read(path)? else {
        return Ok(Authorized(None));
    };

    let from_env = std::env::var(PASSWORD_ENV).ok().filter(|v| !v.is_empty());
    if let Some(given) = supplied.map(str::to_string).or(from_env) {
        if given == expected {
            return Ok(Authorized(Some(given)));
        }
        bail!("wrong password");
    }

    for attempt in 1..=MAX_TRIES {
        let given = prompt.ask("Password: ").map_err(|_| {
            anyhow::anyhow!(
                "a password is set; pass --password <password> or set {PASSWORD_ENV}"
            )
        })?;
        if given == expected {
            return Ok(Authorized(Some(given)));
        }
        if attempt < MAX_TRIES {
            eprintln!("Wrong password, try again.");
        }
    }
    bail!("wrong password ({MAX_TRIES} tries)")
}

/// The daemon's check of a password carried in a request: true when no
/// password is set or `given` matches it. An unreadable password file fails
/// closed.
pub fn matches(path: &Path, given: Option<&str>) -> bool {
    match read(path) {
        Ok(None) => true,
        Ok(Some(expected)) => given == Some(expected.as_str()),
        Err(_) => false,
    }
}

/// The new password for `--set-password`: `--new-password`, then
/// `LCT_NEW_PASSWORD`, then a hidden prompt asked twice.
pub fn new_password(supplied: Option<&str>, prompt: &mut dyn Prompt) -> Result<String> {
    let from_env = std::env::var(NEW_PASSWORD_ENV).ok().filter(|v| !v.is_empty());
    if let Some(value) = supplied.map(str::to_string).or(from_env) {
        validate_new(&value)?;
        return Ok(value);
    }
    let first = prompt.ask("New password: ").map_err(|_| {
        anyhow::anyhow!("no terminal; pass --new-password <password> or set {NEW_PASSWORD_ENV}")
    })?;
    validate_new(&first)?;
    let second = prompt.ask("Repeat new password: ")?;
    if first != second {
        bail!("the two passwords do not match; nothing changed");
    }
    Ok(first)
}

/// `--set-password`: ask for the current password when one is set, then store
/// the new one. Returns the token for the new password, so an open menu keeps
/// working after the password was changed from it.
pub fn set(
    path: &Path,
    current: Option<&str>,
    new: Option<&str>,
    prompt: &mut dyn Prompt,
) -> Result<Authorized> {
    authorize(path, current, prompt)?;
    let value = new_password(new, prompt)?;
    write(path, &value)?;
    Ok(Authorized(Some(value)))
}

/// `--unset-password`: ask for the current password, then delete the file.
/// Succeeds with nothing to do when no password is set.
pub fn unset(path: &Path, current: Option<&str>, prompt: &mut dyn Prompt) -> Result<bool> {
    if !is_set(path) {
        return Ok(false);
    }
    authorize(path, current, prompt)?;
    remove(path)?;
    Ok(true)
}

/// Read a line from the terminal with echo turned off.
pub fn read_hidden(prompt: &str) -> Result<String> {
    let stdin = io::stdin();
    if !stdin.is_terminal() {
        bail!("standard input is not a terminal");
    }
    let mut stderr = io::stderr();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;

    let fd = libc::STDIN_FILENO;
    // SAFETY: termios is plain data; tcgetattr fills it for a terminal fd.
    let mut original: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(fd, &mut original) } != 0 {
        bail!("failed to read terminal settings");
    }
    let mut hidden = original;
    hidden.c_lflag &= !libc::ECHO;
    hidden.c_lflag |= libc::ECHONL;
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &hidden) };

    let mut line = String::new();
    let result = stdin.lock().read_line(&mut line);
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &original) };
    result.context("failed to read password")?;

    Ok(line.trim_end_matches(['\n', '\r']).to_string())
}

/// `~/.config/lct/password` of the person who ran the command.
pub fn path() -> Result<PathBuf> {
    Ok(crate::paths::Paths::under(&invoking_home()?).password)
}

/// True when running as root (for example through sudo).
pub fn running_as_root() -> bool {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

/// Home directory of the person who ran the command. Under `sudo` that is the
/// invoking user (from `SUDO_USER`), not root, so `sudo … --unblock-youtube`
/// checks the same password file the TUI uses.
pub fn invoking_home() -> Result<PathBuf> {
    if running_as_root() {
        if let Some(home) = std::env::var("SUDO_USER")
            .ok()
            .filter(|u| !u.is_empty() && u != "root")
            .and_then(|user| user_home(&user))
        {
            return Ok(home);
        }
    }
    crate::paths::home_dir()
}

fn user_home(user: &str) -> Option<PathBuf> {
    let name = std::ffi::CString::new(user).ok()?;
    // SAFETY: getpwnam returns a pointer into static storage or null; we copy
    // the directory out before any other passwd call.
    unsafe {
        let entry = libc::getpwnam(name.as_ptr());
        if entry.is_null() || (*entry).pw_dir.is_null() {
            return None;
        }
        let dir = std::ffi::CStr::from_ptr((*entry).pw_dir);
        Some(PathBuf::from(dir.to_string_lossy().into_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Mutex;

    /// Tests that read `LCT_PASSWORD` must not run while another sets it.
    static ENV_LOCK: Mutex<()> = Mutex::new(());

    /// Hold the lock and start with neither password variable set, whatever
    /// the environment the tests were started from.
    fn clean_env() -> std::sync::MutexGuard<'static, ()> {
        let guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        std::env::remove_var(PASSWORD_ENV);
        std::env::remove_var(NEW_PASSWORD_ENV);
        guard
    }

    struct Scripted(Vec<&'static str>, u32);

    impl Prompt for Scripted {
        fn ask(&mut self, _prompt: &str) -> Result<String> {
            self.1 += 1;
            if self.0.is_empty() {
                bail!("no terminal");
            }
            Ok(self.0.remove(0).to_string())
        }
    }

    fn setup(label: &str) -> (TempDir, PathBuf) {
        let dir = TempDir::new(label);
        let path = dir.path().join(".config/lct/password");
        (dir, path)
    }

    #[test]
    fn write_read_remove_with_mode_0600() {
        let (_dir, path) = setup("pw-write");
        assert!(!is_set(&path));
        write(&path, "hunter2").unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("hunter2"));
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        remove(&path).unwrap();
        assert!(!is_set(&path));
        remove(&path).unwrap();
    }

    #[test]
    fn hand_edited_trailing_newline_is_ignored() {
        let (_dir, path) = setup("pw-newline");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "secret\n").unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("secret"));
        fs::write(&path, "").unwrap();
        assert!(!is_set(&path));
    }

    #[test]
    fn unreadable_password_file_fails_closed() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-unreadable");
        // A directory where the file should be: exists but cannot be read.
        fs::create_dir_all(&path).unwrap();
        assert!(read(&path).is_err());
        assert!(is_set(&path));
        assert!(authorize(&path, Some("x"), &mut Scripted(vec![], 0)).is_err());
    }

    #[test]
    fn rejects_empty_and_multiline_passwords() {
        let (_dir, path) = setup("pw-invalid");
        assert!(write(&path, "").is_err());
        assert!(write(&path, "a\nb").is_err());
        assert!(!path.exists());
    }

    #[test]
    fn no_password_means_no_prompt() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-none");
        let mut prompt = Scripted(vec![], 0);
        authorize(&path, None, &mut prompt).unwrap();
        authorize(&path, Some("anything"), &mut prompt).unwrap();
        assert_eq!(prompt.1, 0);
    }

    #[test]
    fn supplied_password_is_checked_once() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-supplied");
        write(&path, "right").unwrap();
        let mut prompt = Scripted(vec!["right"], 0);
        authorize(&path, Some("right"), &mut prompt).unwrap();
        let err = authorize(&path, Some("wrong"), &mut prompt).unwrap_err();
        assert_eq!(err.to_string(), "wrong password");
        assert_eq!(prompt.1, 0, "a supplied password must not fall back to a prompt");
    }

    #[test]
    fn env_password_is_used_when_no_flag() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-env");
        write(&path, "fromenv").unwrap();
        let mut prompt = Scripted(vec![], 0);
        std::env::set_var(PASSWORD_ENV, "fromenv");
        let ok = authorize(&path, None, &mut prompt);
        std::env::set_var(PASSWORD_ENV, "nope");
        let bad = authorize(&path, None, &mut prompt);
        // The flag wins over the environment.
        let flag = authorize(&path, Some("fromenv"), &mut prompt);
        std::env::remove_var(PASSWORD_ENV);
        ok.unwrap();
        assert!(bad.is_err());
        flag.unwrap();
    }

    #[test]
    fn prompt_allows_three_tries() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-tries");
        write(&path, "pw").unwrap();

        let mut third_time = Scripted(vec!["a", "b", "pw"], 0);
        authorize(&path, None, &mut third_time).unwrap();
        assert_eq!(third_time.1, 3);

        let mut never = Scripted(vec!["a", "b", "c", "pw"], 0);
        let err = authorize(&path, None, &mut never).unwrap_err();
        assert!(err.to_string().contains("wrong password"));
        assert_eq!(never.1, 3);
    }

    #[test]
    fn no_terminal_and_no_flag_says_how_to_pass_it() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-notty");
        write(&path, "pw").unwrap();
        let err = authorize(&path, None, &mut Scripted(vec![], 0)).unwrap_err();
        assert!(err.to_string().contains("--password"));
    }

    #[test]
    fn set_asks_for_current_before_changing() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-set");
        // First set: no current password needed.
        set(&path, None, None, &mut Scripted(vec!["one", "one"], 0)).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("one"));

        // Change with the wrong current password: unchanged.
        let err = set(&path, Some("bad"), Some("two"), &mut Scripted(vec![], 0)).unwrap_err();
        assert!(err.to_string().contains("wrong password"));
        assert_eq!(read(&path).unwrap().as_deref(), Some("one"));

        // Interactive change: current, then new twice.
        set(&path, None, None, &mut Scripted(vec!["one", "two", "two"], 0)).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("two"));

        // Non-interactive change.
        set(&path, Some("two"), Some("three"), &mut Scripted(vec![], 0)).unwrap();
        assert_eq!(read(&path).unwrap().as_deref(), Some("three"));
    }

    #[test]
    fn unset_needs_the_current_password() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-unset");
        assert!(!unset(&path, None, &mut Scripted(vec![], 0)).unwrap());
        write(&path, "pw").unwrap();
        assert!(unset(&path, Some("nope"), &mut Scripted(vec![], 0)).is_err());
        assert!(is_set(&path));
        assert!(unset(&path, None, &mut Scripted(vec!["x", "pw"], 0)).unwrap());
        assert!(!is_set(&path));
    }

    #[test]
    fn authorized_carries_the_checked_password_and_hides_it() {
        let _env = clean_env();
        let (_dir, path) = setup("pw-token");
        assert_eq!(authorize(&path, None, &mut Scripted(vec![], 0)).unwrap().password(), None);
        write(&path, "pw").unwrap();
        let token = authorize(&path, None, &mut Scripted(vec!["pw"], 0)).unwrap();
        assert_eq!(token.password(), Some("pw"));
        assert_eq!(format!("{token:?}"), "Authorized(..)");
        assert_eq!(authorize(&path, Some("pw"), &mut Scripted(vec![], 0)).unwrap().password(), Some("pw"));
    }

    #[test]
    fn daemon_side_match() {
        let (_dir, path) = setup("pw-match");
        assert!(matches(&path, None));
        assert!(matches(&path, Some("x")));
        write(&path, "pw").unwrap();
        assert!(matches(&path, Some("pw")));
        assert!(!matches(&path, Some("nope")));
        assert!(!matches(&path, None));
        remove(&path).unwrap();
        fs::create_dir_all(&path).unwrap();
        assert!(!matches(&path, Some("pw")));
    }

    #[test]
    fn new_password_must_match_twice() {
        let _env = clean_env();
        assert_eq!(
            new_password(None, &mut Scripted(vec!["x1", "x1"], 0)).unwrap(),
            "x1"
        );
        assert!(new_password(None, &mut Scripted(vec!["x1", "x2"], 0)).is_err());
        assert_eq!(
            new_password(Some("given"), &mut Scripted(vec![], 0)).unwrap(),
            "given"
        );
        assert!(new_password(Some("two\nlines"), &mut Scripted(vec![], 0)).is_err());
    }
}
