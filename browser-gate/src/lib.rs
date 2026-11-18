//! browser-gate — pause and resume web browsers for a restricted account.
//!
//! Every browser gets a user-level `.desktop` override in
//! `~/.local/share/applications/` whose `Exec` points at a tiny guard. Menu
//! clicks, taskbar pins, desktop icons and Discord links all resolve through
//! that `Exec`, so they all hit the gate. Because the overrides are *user*
//! files, package upgrades cannot undo them and no root is needed.
//!
//! Locked browsers stay visible (renamed `... (paused)`) and pop a friendly
//! notice when clicked — better for a child than icons silently vanishing.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use chrono::Local;

pub const MARKER: &str = "# browser-gate: generated override — delete this file to re-enable";
pub const DEFAULT_BROWSERS: [&str; 2] = ["firefox", "chromium"];
/// Apps a guard is allowed to reach. Kept explicit so a tampered override
/// cannot turn the gate into a "launch anything as the user" helper.
const LAUNCH_DIR: &str = "/usr/bin";

// ---------------------------------------------------------------- paths -----

#[derive(Debug, Clone)]
pub struct GatePaths {
    pub state: PathBuf,
    pub until: PathBuf,
    pub log: PathBuf,
    pub guard: PathBuf,
    pub apps: PathBuf,
    pub system_apps: PathBuf,
}

impl GatePaths {
    pub fn new() -> Result<Self> {
        let home = home_dir()?;
        let config_home = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"));
        let data_home = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));

        let conf = config_home.join("browser-gate");
        let data = data_home.join("browser-gate");

        Ok(Self {
            state: conf.join("state"),
            until: conf.join("until"),
            log: conf.join("log"),
            guard: data.join("block"),
            apps: data_home.join("applications"),
            system_apps: PathBuf::from("/usr/share/applications"),
        })
    }
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .context("HOME is not set")
}

// ---------------------------------------------------------------- state -----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    On,
    Off,
    OffDrift,
    OnDrift,
    Unknown,
}

impl GateState {
    pub fn as_str(self) -> &'static str {
        match self {
            GateState::On => "on",
            GateState::Off => "off",
            GateState::OffDrift => "off (overrides missing)",
            GateState::OnDrift => "on (overrides still present)",
            GateState::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone)]
pub struct GateStatus {
    pub state: GateState,
    pub blocked: Vec<String>,
    pub installed: Vec<String>,
    pub minutes_left: Option<u64>,
    pub wake_at: Option<String>,
}

impl GateStatus {
    pub fn is_locked(&self) -> bool {
        matches!(self.state, GateState::Off | GateState::OffDrift)
    }
    pub fn summary(&self) -> String {
        match self.state {
            GateState::On | GateState::OnDrift => "browsers enabled".to_string(),
            GateState::Off | GateState::OffDrift => match self.minutes_left {
                Some(m) => format!(
                    "browsers paused ({} min left{})",
                    m,
                    self.wake_at
                        .as_deref()
                        .map(|w| format!(", back at {w}"))
                        .unwrap_or_default()
                ),
                None => "browsers paused (until enabled)".to_string(),
            },
            GateState::Unknown => "browsers: unknown".to_string(),
        }
    }
}

// ---------------------------------------------------------------- gate -----

pub struct Gate {
    pub paths: GatePaths,
}

impl Gate {
    pub fn new() -> Result<Self> {
        Ok(Self {
            paths: GatePaths::new()?,
        })
    }

    fn log(&self, msg: &str) {
        if let Some(parent) = self.paths.log.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let stamp = Local::now().format("%F %T");
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.paths.log)
        {
            let _ = writeln!(f, "{stamp} {msg}");
        }
    }

    fn state_get(&self) -> String {
        fs::read_to_string(&self.paths.state)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".to_string())
    }

    fn state_set(&self, value: &str) -> Result<()> {
        if let Some(parent) = self.paths.state.parent() {
            fs::create_dir_all(parent).context("failed to create browser-gate config dir")?;
        }
        fs::write(&self.paths.state, format!("{}\n", value))
            .context("failed to write browser-gate state")
    }

    /// Browsers that actually exist on this box, restricted to `names`.
    pub fn installed(&self, names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter(|n| self.paths.system_apps.join(format!("{n}.desktop")).exists())
            .cloned()
            .collect()
    }

    fn minutes_left(&self) -> Option<u64> {
        let raw = fs::read_to_string(&self.paths.until).ok()?;
        let until: u64 = raw.trim().parse().ok()?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
        let diff = until.checked_sub(now)?;
        if diff == 0 {
            return None;
        }
        Some((diff + 59) / 60)
    }

    fn wake_at(&self) -> Option<String> {
        let raw = fs::read_to_string(&self.paths.until).ok()?;
        let until: u64 = raw.trim().parse().ok()?;
        let dt = chrono::DateTime::<Local>::from(UNIX_EPOCH + Duration::from_secs(until));
        Some(dt.format("%H:%M").to_string())
    }

    pub fn status(&self, names: &[String]) -> GateStatus {
        let installed = self.installed(names);
        let blocked: Vec<String> = installed
            .iter()
            .filter(|b| {
                let dst = self.paths.apps.join(format!("{b}.desktop"));
                fs::read_to_string(&dst)
                    .map(|c| c.lines().next().map(|l| l.contains(MARKER)).unwrap_or(false))
                    .unwrap_or(false)
            })
            .cloned()
            .collect();

        let raw = self.state_get();
        // Trust the filesystem over the state file: a lock is only real when
        // the override launchers are actually in place.
        let state = match (raw.as_str(), blocked.is_empty()) {
            ("off", false) => GateState::Off,
            ("off", true) => GateState::OffDrift,
            ("on", true) => GateState::On,
            ("on", false) => GateState::OnDrift,
            _ => GateState::Unknown,
        };

        GateStatus {
            state,
            blocked,
            installed,
            minutes_left: self.minutes_left(),
            wake_at: self.wake_at(),
        }
    }

    fn write_guard(&self, bin: &str) -> Result<()> {
        if let Some(parent) = self.paths.guard.parent() {
            fs::create_dir_all(parent).context("failed to create browser-gate data dir")?;
        }
        let body = format!(
            "#!/bin/bash\n# Written by browser-gate. Do not edit; rerun 'browser-gate off' instead.\nexec \"{bin}\" _clicked \"$@\"\n"
        );
        fs::write(&self.paths.guard, body).context("failed to write guard")?;
        let mut perms = fs::metadata(&self.paths.guard)?.permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&self.paths.guard, perms).context("failed to chmod guard")?;
        Ok(())
    }

    /// Rewrite a system `.desktop` into a locked override: every `Exec=` goes
    /// through the guard and the visible name gets a `(paused)` suffix.
    /// Everything else (icon, StartupWMClass, mimetypes) is inherited so
    /// taskbar pins and default-browser handling keep working.
    fn write_override(&self, src: &Path, dst: &Path, guard: &str, which: &str) -> Result<()> {
        let content = fs::read_to_string(src)
            .with_context(|| format!("failed to read {}", src.display()))?;
        let mut out = String::with_capacity(content.len() + MARKER.len() + 32);
        out.push_str(MARKER);
        out.push('\n');
        let mut named = false;
        for line in content.lines() {
            if line.starts_with("Exec=") {
                out.push_str(&format!("Exec={guard} {which} %u"));
            } else if line.starts_with("Name=") && !named {
                out.push_str(line);
                out.push_str(" (paused)");
                named = true;
            } else {
                out.push_str(line);
            }
            out.push('\n');
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).context("failed to create applications dir")?;
        }
        fs::write(dst, out).with_context(|| format!("failed to write {}", dst.display()))?;
        Ok(())
    }

    /// `minutes`: None = stay locked until resumed; Some(n) = auto-unlock.
    /// `keep`: leave already-running browsers alone.
    pub fn pause(
        &self,
        names: &[String],
        minutes: Option<u64>,
        keep: bool,
        bin: &str,
    ) -> Result<GateStatus> {
        let installed = self.installed(names);
        if installed.is_empty() {
            bail!("no configured browser is installed (looked for: {})", names.join(", "));
        }
        self.write_guard(bin)?;
        self.log(&format!(
            "lock requested for: {} {}",
            installed.join(" "),
            minutes.map(|m| format!("({m}m)")).unwrap_or_default()
        ));

        for b in &installed {
            let src = self.paths.system_apps.join(format!("{b}.desktop"));
            let dst = self.paths.apps.join(format!("{b}.desktop"));

            // Back up a pre-existing user override that is not ours. A plain
            // system `.desktop` copy is not a user override — it looks like the
            // pristine source, so it needs no backup.
            if dst.exists() && !is_pristine_copy(&dst, &src) {
                let first = fs::read_to_string(&dst)
                    .ok()
                    .and_then(|c| c.lines().next().map(str::to_string))
                    .unwrap_or_default();
                if !first.contains(MARKER) {
                    let backup = dst.with_extension("desktop.browser-gate-backup");
                    fs::copy(&dst, &backup).ok();
                    self.log(&format!("backed up existing override: {}", backup.display()));
                }
            }

            self.write_override(&src, &dst, self.paths.guard.to_string_lossy().as_ref(), b)?;
        }

        // Scheduled auto-unlock.
        let _ = fs::remove_file(&self.paths.until);
        if let Some(mins) = minutes.filter(|m| *m > 0) {
            let until = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|e| e.as_secs())
                .unwrap_or(0)
                + mins * 60;
            fs::write(&self.paths.until, until.to_string())
                .context("failed to write auto-unlock deadline")?;
            self.log(&format!("auto-unlock in {mins}m"));
            self.spawn_unlocker(mins, bin);
        }

        self.state_set("off")?;
        self.refresh_menu_cache();

        if !keep {
            let closed = close_running(names);
            if !closed.is_empty() {
                self.log(&format!("closed running: {}", closed.join(" ")));
            }
        }

        Ok(self.status(names))
    }

    pub fn resume(&self, names: &[String]) -> Result<GateStatus> {
        self.log("unlock requested");
        for b in self.installed(names) {
            let dst = self.paths.apps.join(format!("{b}.desktop"));
            if !dst.exists() {
                continue;
            }
            let ours = fs::read_to_string(&dst)
                .ok()
                .and_then(|c| c.lines().next().map(str::to_string))
                .map(|l| l.contains(MARKER))
                .unwrap_or(false);
            if !ours {
                continue;
            }
            fs::remove_file(&dst).ok();
            let backup = dst.with_extension("desktop.browser-gate-backup");
            if backup.exists() {
                let _ = fs::rename(&backup, &dst);
            }
        }
        let _ = fs::remove_file(&self.paths.until);
        self.state_set("on")?;
        self.refresh_menu_cache();
        Ok(self.status(names))
    }

    pub fn toggle(&self, names: &[String], bin: &str) -> Result<GateStatus> {
        if self.status(names).is_locked() {
            self.resume(names)
        } else {
            self.pause(names, None, false, bin)
        }
    }

    /// Called by the guard when a paused browser is clicked.
    pub fn clicked(&self, which: &str, args: &[String]) -> Result<()> {
        // Self-heal: if the gate says we are open, launch the real browser.
        if self.state_get() != "off" {
            return self.launch(which, args);
        }

        let minutes = self.minutes_left();
        let wake = self.wake_at();
        let mut msg = match minutes {
            Some(left) => match wake {
                Some(w) => format!("Browsers are sleeping for {left} more minutes. Back at {w}!"),
                None => format!("Browsers are sleeping for {left} more minutes."),
            },
            None => "Browsers are sleeping. A grown-up will wake them up later.".to_string(),
        };
        msg.push_str("\nFor now: games!");

        self.log("clicked (locked)");
        chime();
        speak("Browsers are sleeping. Time for games!");
        // Auto-dismiss so the notice never sits in front of the kid forever.
        let _ = Command::new("zenity")
            .args([
                "--info",
                "--title=Browsers are asleep",
                "--icon=dialog-information",
                "--no-wrap",
                "--timeout=5",
            ])
            .arg(format!("--text={msg}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        Ok(())
    }

    fn launch(&self, which: &str, args: &[String]) -> Result<()> {
        let allowed = DEFAULT_BROWSERS.contains(&which)
            || self
                .installed(&DEFAULT_BROWSERS.iter().map(|s| s.to_string()).collect::<Vec<_>>())
                .iter()
                .any(|b| b == which);
        if !allowed {
            bail!("refusing to launch unlisted program: {which}");
        }
        let bin = Path::new(LAUNCH_DIR).join(which);
        if !bin.exists() {
            bail!("{} is not installed", bin.display());
        }
        // Detach: the browser outlives the guard.
        Command::new(&bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to launch {}", bin.display()))?;
        Ok(())
    }

    /// Re-run the auto-unlock check; called by the detached sleeper.
    pub fn tick(&self, names: &[String], bin: &str) -> Result<()> {
        let raw = match fs::read_to_string(&self.paths.until) {
            Ok(r) => r,
            Err(_) => return Ok(()),
        };
        let until: u64 = match raw.trim().parse() {
            Ok(u) => u,
            Err(_) => return Ok(()),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|e| e.as_secs())
            .unwrap_or(0);

        if now >= until {
            self.log("auto-unlock fired");
            chime();
            self.resume(names)?;
        } else {
            let secs = until - now;
            self.spawn_unlocker(secs.div_ceil(60), bin);
        }
        Ok(())
    }

    fn spawn_unlocker(&self, minutes: u64, bin: &str) {
        // Detached sleeper: no systemd/timer dependency, survives shell exit.
        let script = format!(
            "sleep {}; exec {} _tick",
            minutes.saturating_mul(60),
            shell_quote(bin)
        );
        let _ = Command::new("setsid")
            .arg("sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    fn refresh_menu_cache(&self) {
        let _ = Command::new("kbuildsycoca6")
            .arg("--noincremental")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .or_else(|_| {
                Command::new("kbuildsycoca")
                    .arg("--noincremental")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
            });
    }
}

/// True when `dst` holds unmodified content of the system desktop file, i.e.
/// nobody had a personal override there before we arrived.
fn is_pristine_copy(dst: &Path, src: &Path) -> bool {
    let (a, b) = match (fs::read_to_string(dst), fs::read_to_string(src)) {
        (Ok(a), Ok(b)) => (a, b),
        _ => return false,
    };
    a.trim() == b.trim()
}

fn close_running(names: &[String]) -> Vec<String> {
    let mut closed = Vec::new();
    for name in names {
        let ok = Command::new("pkill")
            .args(["-TERM", "-x", name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if ok {
            closed.push(name.clone());
        }
    }
    closed
}

fn chime() {
    let a = Command::new("canberra-gtk-play")
        .args(["-i", "complete"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if a {
        return;
    }
    let _ = Command::new("paplay")
        .arg("/usr/share/sounds/freedesktop/stereo/complete.oga")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn speak(text: &str) {
    let _ = Command::new("espeak-ng")
        .args(["-s", "145", text])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn shell_quote(arg: &str) -> String {
    if arg
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':'))
    {
        return arg.to_string();
    }
    format!("\"{}\"", arg.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Best-effort path to this binary for the guard script, so the gate keeps
/// working from any install location (PATH, /usr/bin, sibling build dir).
pub fn resolve_bin() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if exe.file_name().and_then(|n| n.to_str()) == Some("browser-gate") && exe.exists() {
            return exe.to_string_lossy().into_owned();
        }
        if let Some(dir) = exe.parent() {
            let sibling = dir.join("browser-gate");
            if sibling.exists() {
                return sibling.to_string_lossy().into_owned();
            }
        }
    }
    "browser-gate".to_string()
}

pub fn names_or_default(names: Option<Vec<String>>) -> Vec<String> {
    match names {
        Some(v) if !v.is_empty() => v,
        _ => DEFAULT_BROWSERS.iter().map(|s| s.to_string()).collect(),
    }
}
