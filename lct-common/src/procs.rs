//! Closing processes by name, for the one place LCT does that: browser-gate
//! closing the paused browsers.
//!
//! A process is signalled only when it is positively identified: it belongs
//! to this user (real and effective uid), it is a whole process and not a
//! thread, and both its name (`comm`) and the file name of its executable are
//! exactly the name asked for. A program that only renames itself, or a
//! thread with that name inside some other process, is never matched.
//!
//! The signal goes through a pidfd opened before the final identity check,
//! so a process that exited and had its pid reused in between is never hit.
//!
//! The daemon and the overlay are never stopped this way: systemd owns them
//! (see the TUI's service units).

use std::fs;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;

/// The longest name the kernel keeps in `comm`; longer names never match.
pub const MAX_NAME: usize = 15;

/// Pids of this user's processes whose name and executable are exactly
/// `name`.
pub fn find_own(name: &str) -> Vec<u32> {
    if !valid_name(name) {
        return Vec::new();
    }
    // Listing /proc gives processes only; thread ids are not listed.
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| is_own_named(pid, name))
        .collect()
}

/// SIGTERM every process [`find_own`] returns. Returns how many were
/// signalled.
pub fn terminate_own(name: &str) -> usize {
    find_own(name)
        .into_iter()
        .filter(|&pid| terminate_if_named(pid, name))
        .count()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME && !name.contains('/')
}

fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

/// True when `pid` is a process (not a thread) of this user whose `comm`
/// and executable file name are both `name`.
fn is_own_named(pid: u32, name: &str) -> bool {
    let dir = Path::new("/proc").join(pid.to_string());
    let Ok(status) = fs::read_to_string(dir.join("status")) else {
        return false;
    };
    let field = |key: &str| -> Vec<u32> {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key))
            .map(|rest| {
                rest.split_whitespace()
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
            .unwrap_or_default()
    };
    let uid = own_uid();
    let uids = field("Uid:");
    let is_process = field("Tgid:").first() == Some(&pid);
    let owned = uids.len() >= 2 && uids[0] == uid && uids[1] == uid;
    if !is_process || !owned {
        return false;
    }
    let comm = fs::read_to_string(dir.join("comm")).unwrap_or_default();
    if comm.trim_end_matches('\n') != name {
        return false;
    }
    // After a package upgrade the old executable shows as "... (deleted)".
    fs::read_link(dir.join("exe")).is_ok_and(|exe| {
        let exe = exe.to_string_lossy();
        let exe = exe.strip_suffix(" (deleted)").unwrap_or(&exe);
        Path::new(exe).file_name().is_some_and(|f| f == name)
    })
}

/// Open a pidfd for `pid`, check its identity again, then SIGTERM it
/// through the pidfd.
fn terminate_if_named(pid: u32, name: &str) -> bool {
    let Ok(raw_pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: pidfd_open takes a pid and flags and returns a new fd or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, raw_pid, 0) };
    if fd < 0 {
        // Gone, a thread id, or a kernel without pidfds: nothing is sent.
        return false;
    }
    // SAFETY: the fd was just returned by the kernel and is owned here.
    let pidfd = unsafe { OwnedFd::from_raw_fd(fd as i32) };
    // The pidfd now pins this exact process. If the one we scanned exited
    // and its pid was reused before the open, this check fails; if it exits
    // after the open, the signal fails instead of reaching a newcomer.
    if !is_own_named(pid, name) {
        return false;
    }
    // SAFETY: a valid pidfd, a signal number, no siginfo, no flags.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            libc::SIGTERM,
            std::ptr::null::<libc::siginfo_t>(),
            0u32,
        )
    };
    rc == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    /// A process this test owns: a copy of `sleep` under `name`.
    fn decoy(dir: &TempDir, name: &str) -> Child {
        let bin = dir.path().join(name);
        fs::copy("/usr/bin/sleep", &bin).unwrap();
        let child = spawn_retrying(Command::new(&bin).arg("300").stdin(Stdio::null()));
        wait_until(|| comm(child.id()).as_deref() == Some(name));
        child
    }

    /// A test thread forking at the moment another one still has its copy
    /// open for writing makes exec fail with "text file busy" for a moment.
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

    fn comm(pid: u32) -> Option<String> {
        fs::read_to_string(format!("/proc/{pid}/comm"))
            .ok()
            .map(|s| s.trim().to_string())
    }

    fn wait_until(mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "timed out");
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn exit_signal(child: &mut Child) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        let start = Instant::now();
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                return status.signal();
            }
            if start.elapsed() > Duration::from_secs(5) {
                return None;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn alive(child: &mut Child) -> bool {
        child.try_wait().unwrap().is_none()
    }

    fn finish(mut child: Child) {
        let _ = child.kill();
        let _ = child.wait();
    }

    /// A unique name, so nothing outside this test can ever match it.
    fn unique(tag: &str) -> String {
        format!("lct{tag}{}", std::process::id() % 100_000)
    }

    #[test]
    fn closes_exactly_the_named_process_of_this_user() {
        let dir = TempDir::new("procs-named");
        let name = unique("a");
        let mut target = decoy(&dir, &name);
        let mut other = decoy(&dir, &unique("b"));

        assert_eq!(find_own(&name), [target.id()]);
        assert_eq!(terminate_own(&name), 1);
        assert_eq!(exit_signal(&mut target), Some(libc::SIGTERM));
        assert!(
            alive(&mut other),
            "a differently named process was signalled"
        );
        finish(other);
    }

    /// A process that only renamed itself (its `comm`) and a thread that
    /// carries the name inside another process are never matched.
    #[test]
    fn a_renamed_process_or_a_named_thread_is_not_ours() {
        let name = unique("r");
        let script = format!(
            "import threading, time\n\
             open('/proc/self/comm', 'w').write('{name}')\n\
             def worker():\n    open('/proc/thread-self/comm', 'w').write('{name}')\n    time.sleep(300)\n\
             threading.Thread(target=worker, daemon=True).start()\n\
             time.sleep(300)\n"
        );
        let Ok(mut python) = Command::new("python3")
            .args(["-c", &script])
            .stdin(Stdio::null())
            .spawn()
        else {
            eprintln!("skipped: python3 is not installed");
            return;
        };
        let pid = python.id();
        wait_until(|| {
            comm(pid).as_deref() == Some(&name)
                && fs::read_dir(format!("/proc/{pid}/task")).is_ok_and(|t| t.count() >= 2)
        });
        assert!(find_own(&name).is_empty());
        assert_eq!(terminate_own(&name), 0);
        thread::sleep(Duration::from_millis(200));
        assert!(alive(&mut python), "a renamed process was signalled");
        finish(python);
    }

    #[test]
    fn empty_long_or_path_names_match_nothing() {
        for name in ["", "a/b", "sixteen-chars-xx"] {
            assert!(find_own(name).is_empty(), "{name:?}");
            assert_eq!(terminate_own(name), 0, "{name:?}");
        }
    }

    #[test]
    fn a_thread_id_is_never_signalled() {
        let dir = TempDir::new("procs-thread");
        let name = unique("t");
        let mut target = decoy(&dir, &name);
        // A thread id of this test process, passed off as the pid.
        let tid = fs::read_dir("/proc/thread-self/..")
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
            .find(|&t| t != std::process::id());
        if let Some(tid) = tid {
            assert!(!is_own_named(tid, &name));
            assert!(!terminate_if_named(tid, &name));
        }
        assert!(alive(&mut target));
        finish(target);
    }
}
