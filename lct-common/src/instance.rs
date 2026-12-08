//! The daemon's single-instance lock (`~/.config/lct/lct.lock`).
//!
//! The running daemon holds an exclusive `flock` on the file for as long as
//! it lives; the kernel drops it when the process ends, however it ends. So
//! "is a daemon running for this HOME" is answered by the lock itself, with
//! no pid file, process name or signal involved.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};

/// How long [`acquire`] waits for a lock that is held only for a moment
/// (by [`is_running`] probing it).
const ACQUIRE_TRIES: u32 = 40;
const ACQUIRE_STEP: Duration = Duration::from_millis(25);

fn flock(file: &File, op: i32) -> io::Result<()> {
    // SAFETY: a valid open fd and a flock operation.
    if unsafe { libc::flock(file.as_raw_fd(), op | libc::LOCK_NB) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn held_elsewhere(err: &io::Error) -> bool {
    err.raw_os_error() == Some(libc::EWOULDBLOCK)
}

/// Take the lock for the daemon, or fail when another daemon holds it.
/// Keep the returned file open for the life of the daemon.
pub fn acquire(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("failed to open lock file {}", path.display()))?;
    for _ in 0..ACQUIRE_TRIES {
        match flock(&file, libc::LOCK_EX) {
            Ok(()) => return Ok(file),
            // A status probe holds it for a moment; a daemon holds it for good.
            Err(e) if held_elsewhere(&e) => thread::sleep(ACQUIRE_STEP),
            Err(e) => return Err(anyhow::Error::new(e).context("failed to acquire instance lock")),
        }
    }
    bail!("another lct instance is already running; exiting")
}

/// True while an `lct` daemon for this HOME is running.
pub fn is_running(path: &Path) -> bool {
    let Ok(file) = File::open(path) else {
        return false;
    };
    match flock(&file, libc::LOCK_SH) {
        // Released again when `file` is dropped.
        Ok(()) => false,
        Err(e) => held_elsewhere(&e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn the_lock_says_whether_a_daemon_runs() {
        let dir = TempDir::new("instance");
        let path = dir.path().join("lct.lock");
        assert!(!is_running(&path));

        let held = acquire(&path).unwrap();
        assert!(is_running(&path));
        let err = acquire(&path).unwrap_err().to_string();
        assert!(err.contains("already running"), "{err}");

        drop(held);
        assert!(!is_running(&path));
        // Probing does not keep the lock.
        let _again = acquire(&path).unwrap();
    }
}
