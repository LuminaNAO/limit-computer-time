//! Shared by the TUI's integration tests: the TUI on a pseudo-terminal.

#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const TIMEOUT: Duration = Duration::from_secs(20);

/// The TUI on a pseudo-terminal that is its controlling terminal, as over SSH.
pub struct Pty {
    pub child: Child,
    master: fs::File,
    output: Arc<Mutex<Vec<u8>>>,
    pub seen: usize,
}

impl Pty {
    pub fn spawn(mut command: Command) -> Self {
        let (mut master, mut slave) = (0, 0);
        let size = libc::winsize {
            ws_row: 60,
            ws_col: 160,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: openpty fills two fds; the null name and termios are allowed.
        let rc = unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null(),
                &size,
            )
        };
        assert_eq!(rc, 0, "openpty failed");
        // SAFETY: both fds were just opened and are owned here.
        let (master, slave) =
            unsafe { (fs::File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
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
        Self {
            child,
            master,
            output,
            seen: 0,
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.output.lock().unwrap()).into_owned()
    }

    /// Wait for `needle` in the output after the last match.
    pub fn expect(&mut self, needle: &str) {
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
    pub fn since(&self, mark: usize) -> String {
        self.text().get(mark..).unwrap_or_default().to_string()
    }

    pub fn send(&mut self, input: &str) {
        // Let the program reach its read first, so keys are not merged.
        thread::sleep(Duration::from_millis(150));
        self.master.write_all(input.as_bytes()).unwrap();
        self.master.flush().unwrap();
    }

    pub fn wait(mut self) -> (i32, String) {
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
