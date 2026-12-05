//! Requests to the daemon: start a break, cancel a break, add extra time
//! today, reset today's usage.
//!
//! The daemon is the only writer of `state.json`. The TUI (menu or command
//! line) asks for a change by dropping one JSON file per request into
//! `~/.config/lct/requests/`; the daemon takes each file, applies it, and
//! records the outcome under its id in `state.json`. [`send`] waits for that
//! outcome, so the caller learns whether the change really happened.
//!
//! Loosening requests carry the password the caller checked, and the daemon
//! checks it again against the password file, so writing a request file by
//! hand does not get round the password. Request files are mode 0600.
//!
//! A request the daemon does not pick up within [`REPLY_TIMEOUT`] is withdrawn,
//! and the daemon ignores a request that is older than [`REQUEST_TTL_SECONDS`]
//! or was made on another day, so "add 30 minutes" can never land tomorrow.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::password::Authorized;
use crate::paths::Paths;
use crate::state::{state_is_stale, unix_now, State};

/// How long [`send`] waits for the daemon (it ticks once a second).
pub const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// The daemon drops requests older than this.
pub const REQUEST_TTL_SECONDS: u64 = 60;
/// Requests handled per daemon tick; the rest wait for the next tick.
const MAX_PER_TICK: usize = 32;
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RequestKind {
    /// Start a break of this many minutes now.
    Break { minutes: u64 },
    /// End the running break and start a fresh stint.
    CancelBreak,
    /// Add minutes to today's remaining time (today only).
    AddMinutes { minutes: u64 },
    /// Today's used time back to 0; extra time cleared.
    ResetToday,
}

impl RequestKind {
    /// True for requests that loosen the limits and so need the password.
    pub fn loosens(self) -> bool {
        !matches!(self, Self::Break { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    /// Local date the request was made on.
    pub date: NaiveDate,
    /// Unix time the request was made.
    pub created_at: u64,
    pub action: RequestKind,
    /// The parent password, for loosening requests when one is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// What the daemon did with a request, recorded in `state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestOutcome {
    pub id: String,
    pub applied: bool,
    pub message: String,
}

impl Request {
    pub fn new(action: RequestKind, date: NaiveDate, created_at: u64) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        Self {
            // Zero-padded so file names sort in the order they were made.
            id: format!("{nanos:024}-{}", std::process::id()),
            date,
            created_at,
            action,
            password: None,
        }
    }

    pub fn path_in(&self, dir: &Path) -> PathBuf {
        dir.join(format!("{}.json", self.id))
    }

    /// Write the request atomically into `dir`; returns its path.
    pub fn submit(&self, dir: &Path) -> Result<PathBuf> {
        let path = self.path_in(dir);
        write_atomic(&path, serde_json::to_string_pretty(self)?.as_bytes(), 0o600)?;
        Ok(path)
    }

    /// Err with the reason when the request is from another day or too old.
    pub fn check_fresh(&self, today: NaiveDate, now: u64) -> Result<(), String> {
        if self.date != today {
            return Err(format!(
                "The request was made on {} and the day has changed.",
                self.date
            ));
        }
        if now.saturating_sub(self.created_at) > REQUEST_TTL_SECONDS {
            return Err("The request is too old.".to_string());
        }
        Ok(())
    }
}

/// Take the pending requests out of `dir`, oldest first. Each file is first
/// claimed by renaming it, so a client that withdraws its request (deletes
/// the file) at the same moment either wins, and the request is not applied,
/// or loses and waits for the outcome. Every claimed file is deleted; one
/// that does not parse is logged and dropped. Temp files from an unfinished
/// atomic write are left for the next tick.
pub fn drain(dir: &Path) -> Vec<Request> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            // Left behind by a daemon that died mid-claim (only one daemon
            // runs, so any claimed file here is stale).
            let leftover = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(".claimed-"));
            if leftover {
                let _ = fs::remove_file(path);
            }
            !leftover
        })
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".json") && !n.starts_with('.'))
        })
        .collect();
    files.sort();
    files.truncate(MAX_PER_TICK);

    let mut requests = Vec::new();
    for path in files {
        let mut claimed_name = std::ffi::OsString::from(".claimed-");
        claimed_name.push(path.file_name().unwrap_or_default());
        let claimed = path.with_file_name(claimed_name);
        if fs::rename(&path, &claimed).is_err() {
            // Withdrawn by the client in the meantime.
            continue;
        }
        let contents = fs::read_to_string(&claimed);
        if let Err(e) = fs::remove_file(&claimed) {
            eprintln!("lct: failed to remove request {}: {e}", claimed.display());
        }
        match contents
            .map_err(anyhow::Error::from)
            .and_then(|c| serde_json::from_str::<Request>(&c).map_err(anyhow::Error::from))
        {
            Ok(request) => requests.push(request),
            Err(e) => eprintln!("lct: ignored broken request {}: {e:#}", path.display()),
        }
    }
    requests
}

/// Ask the daemon to apply `action` and wait for its answer.
///
/// Loosening requests need an [`Authorized`] token, which only a successful
/// password check hands out. Errors (nothing changed) when the daemon is not
/// running or does not answer in time; a request it declined comes back as
/// `Ok` with `applied == false` and the reason.
pub fn send(
    paths: &Paths,
    action: RequestKind,
    auth: Option<&Authorized>,
) -> Result<RequestOutcome> {
    send_with_timeout(paths, action, auth, REPLY_TIMEOUT)
}

pub fn send_with_timeout(
    paths: &Paths,
    action: RequestKind,
    auth: Option<&Authorized>,
    timeout: Duration,
) -> Result<RequestOutcome> {
    if action.loosens() && auth.is_none() {
        bail!("this change needs the parent password");
    }
    if state_is_stale(&paths.state) {
        bail!("the lct daemon is not running, so nothing was changed (start the service first)");
    }

    let mut request = Request::new(action, Local::now().date_naive(), unix_now());
    request.password = auth.and_then(|a| a.password().map(str::to_string));
    let file = request.submit(&paths.requests)?;
    if let Some(outcome) = wait_for_outcome(&paths.state, &request.id, timeout) {
        return Ok(outcome);
    }

    match fs::remove_file(&file) {
        Ok(()) => bail!(
            "the lct daemon did not answer within {}s; the request was withdrawn and nothing changed",
            timeout.as_secs_f32()
        ),
        // The daemon took it just now: give it the same time again to report.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            wait_for_outcome(&paths.state, &request.id, timeout).context(
                "the lct daemon took the request but reported no result; check --status",
            )
        }
        Err(e) => Err(e).with_context(|| format!("failed to withdraw {}", file.display())),
    }
}

fn wait_for_outcome(state_path: &Path, id: &str, timeout: Duration) -> Option<RequestOutcome> {
    let start = Instant::now();
    loop {
        if let Some(outcome) = State::load(state_path)
            .and_then(|state| state.requests_done.into_iter().find(|o| o.id == id))
        {
            return Some(outcome);
        }
        if start.elapsed() >= timeout {
            return None;
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password;
    use crate::testutil::TempDir;

    fn today() -> NaiveDate {
        Local::now().date_naive()
    }

    fn auth(dir: &TempDir) -> Authorized {
        // No password file: authorized straight away.
        struct NoPrompt;
        impl password::Prompt for NoPrompt {
            fn ask(&mut self, _: &str) -> Result<String> {
                bail!("no terminal")
            }
        }
        password::authorize(&dir.path().join("no-password"), None, &mut NoPrompt).unwrap()
    }

    #[test]
    fn only_a_break_is_open() {
        assert!(!RequestKind::Break { minutes: 5 }.loosens());
        assert!(RequestKind::CancelBreak.loosens());
        assert!(RequestKind::AddMinutes { minutes: 5 }.loosens());
        assert!(RequestKind::ResetToday.loosens());
    }

    #[test]
    fn submit_and_drain_in_order() {
        let dir = TempDir::new("req-drain");
        let a = Request::new(RequestKind::AddMinutes { minutes: 30 }, today(), 1);
        let b = Request::new(RequestKind::ResetToday, today(), 2);
        b.submit(dir.path()).unwrap();
        a.submit(dir.path()).unwrap();
        // Half-written temp file and a stray file: not requests.
        fs::write(dir.path().join("x.json.tmp.1"), "{").unwrap();
        fs::write(dir.path().join("broken.json"), "nope").unwrap();
        fs::write(dir.path().join(".claimed-old.json"), "{}").unwrap();

        let drained = drain(dir.path());
        assert_eq!(drained, vec![a, b]);
        let left: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, vec!["x.json.tmp.1".to_string()]);
        assert!(drain(dir.path()).is_empty());
        assert!(drain(&dir.path().join("missing")).is_empty());
    }

    #[test]
    fn json_shape_is_stable() {
        let r = Request {
            id: "1-2".into(),
            date: NaiveDate::from_ymd_opt(2026, 12, 5).unwrap(),
            created_at: 7,
            action: RequestKind::AddMinutes { minutes: 30 },
            password: None,
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(
            json,
            r#"{"id":"1-2","date":"2026-12-05","created_at":7,"action":{"kind":"add_minutes","minutes":30}}"#
        );
        let cancel = serde_json::to_string(&RequestKind::CancelBreak).unwrap();
        assert_eq!(cancel, r#"{"kind":"cancel_break"}"#);
    }

    #[test]
    fn stale_or_other_day_requests_are_refused() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
        let r = Request::new(RequestKind::ResetToday, day, 1000);
        assert!(r.check_fresh(day, 1000 + REQUEST_TTL_SECONDS).is_ok());
        assert!(r.check_fresh(day, 1001 + REQUEST_TTL_SECONDS).is_err());
        assert!(r.check_fresh(day.succ_opt().unwrap(), 1000).is_err());
    }

    #[test]
    fn loosening_request_without_password_check_is_refused() {
        let dir = TempDir::new("req-auth");
        let paths = Paths::under(dir.path());
        let err = send(&paths, RequestKind::ResetToday, None).unwrap_err();
        assert!(err.to_string().contains("password"), "{err}");
        assert!(!paths.requests.exists());
    }

    #[test]
    fn no_daemon_means_nothing_is_queued() {
        let dir = TempDir::new("req-nodaemon");
        let paths = Paths::under(dir.path());
        let token = auth(&dir);
        let err = send(&paths, RequestKind::CancelBreak, Some(&token)).unwrap_err();
        assert!(err.to_string().contains("not running"), "{err}");
        assert!(!paths.requests.exists());
    }

    #[test]
    fn unanswered_request_is_withdrawn() {
        let dir = TempDir::new("req-withdraw");
        let paths = Paths::under(dir.path());
        let mut state = State::fresh(&crate::config::Config::default(), today());
        state.save(&paths.state).unwrap();
        let err = send_with_timeout(
            &paths,
            RequestKind::Break { minutes: 5 },
            None,
            Duration::from_millis(300),
        )
        .unwrap_err();
        assert!(err.to_string().contains("withdrawn"), "{err}");
        assert_eq!(fs::read_dir(&paths.requests).unwrap().count(), 0);
    }

    #[test]
    fn request_file_is_private_and_carries_the_password() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("req-mode");
        let mut r = Request::new(RequestKind::ResetToday, today(), 1);
        r.password = Some("pw".into());
        let path = r.submit(dir.path()).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(drain(dir.path())[0].password.as_deref(), Some("pw"));
        // No password: the key is left out.
        let plain =
            serde_json::to_string(&Request::new(RequestKind::CancelBreak, today(), 1)).unwrap();
        assert!(!plain.contains("password"), "{plain}");
    }

    #[test]
    fn answer_from_the_daemon_is_returned() {
        let dir = TempDir::new("req-answer");
        let paths = Paths::under(dir.path());
        let mut state = State::fresh(&crate::config::Config::default(), today());
        state.save(&paths.state).unwrap();

        let daemon_paths = paths.clone();
        let daemon = thread::spawn(move || {
            for _ in 0..50 {
                let requests = drain(&daemon_paths.requests);
                if let Some(r) = requests.first() {
                    let mut state = State::load(&daemon_paths.state).unwrap();
                    state.record(RequestOutcome {
                        id: r.id.clone(),
                        applied: false,
                        message: "No break is running.".into(),
                    });
                    state.save(&daemon_paths.state).unwrap();
                    return r.action;
                }
                thread::sleep(Duration::from_millis(50));
            }
            panic!("no request arrived");
        });

        let token = auth(&dir);
        let outcome = send(&paths, RequestKind::CancelBreak, Some(&token)).unwrap();
        assert_eq!(daemon.join().unwrap(), RequestKind::CancelBreak);
        assert!(!outcome.applied);
        assert_eq!(outcome.message, "No break is running.");
    }
}
