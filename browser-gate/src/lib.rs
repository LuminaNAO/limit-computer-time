//! browser-gate: pause and resume web browsers for a restricted account.
//!
//! Every browser gets a user-level `.desktop` override in
//! `~/.local/share/applications/` whose `Exec` points at a small guard script.
//! Menu clicks, taskbar pins, desktop icons and links from other apps all go
//! through that `Exec`, so they all hit the gate. The overrides are user
//! files, so package upgrades cannot undo them and no root is needed.
//!
//! Paused browsers stay visible (renamed `... (paused)`) and show a short
//! notice when clicked, which is kinder to a child than icons vanishing.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use chrono::Local;
use lct_common::state::unix_now;

pub const MARKER: &str = "# browser-gate: generated override — delete this file to re-enable";
/// The guard only ever launches programs from here, so a tampered override
/// cannot turn it into a "run anything" helper.
const LAUNCH_DIR: &str = "/usr/bin";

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
        let home = lct_common::paths::home_dir()?;
        let config_home = xdg_dir("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let data_home =
            xdg_dir("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local").join("share"));
        Ok(Self::under(&config_home, &data_home, Path::new("/usr/share/applications")))
    }

    pub fn under(config_home: &Path, data_home: &Path, system_apps: &Path) -> Self {
        let conf = config_home.join("browser-gate");
        Self {
            state: conf.join("state"),
            until: conf.join("until"),
            log: conf.join("log"),
            guard: data_home.join("browser-gate").join("block"),
            apps: data_home.join("applications"),
            system_apps: system_apps.to_path_buf(),
        }
    }
}

fn xdg_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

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
    pub fn unknown() -> Self {
        Self {
            state: GateState::Unknown,
            blocked: Vec::new(),
            installed: Vec::new(),
            minutes_left: None,
            wake_at: None,
        }
    }

    pub fn is_locked(&self) -> bool {
        matches!(self.state, GateState::Off | GateState::OffDrift)
    }

    pub fn summary(&self) -> String {
        match self.state {
            GateState::On | GateState::OnDrift => "browsers enabled".to_string(),
            GateState::Off | GateState::OffDrift => match (self.minutes_left, &self.wake_at) {
                (Some(m), Some(w)) => format!("browsers paused ({m} min left, back at {w})"),
                (Some(m), None) => format!("browsers paused ({m} min left)"),
                (None, _) => "browsers paused (until enabled)".to_string(),
            },
            GateState::Unknown => "browsers: unknown".to_string(),
        }
    }
}

pub struct Gate {
    pub paths: GatePaths,
    /// Close browsers, rebuild the KDE menu cache, start the auto-resume
    /// sleeper and play sounds. Off in tests so they touch only temp files.
    pub desktop_effects: bool,
}

impl Gate {
    pub fn new() -> Result<Self> {
        Ok(Self {
            paths: GatePaths::new()?,
            desktop_effects: true,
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
        fs::write(&self.paths.state, format!("{value}\n"))
            .context("failed to write browser-gate state")
    }

    fn override_path(&self, browser: &str) -> PathBuf {
        self.paths.apps.join(format!("{browser}.desktop"))
    }

    fn system_entry(&self, browser: &str) -> PathBuf {
        self.paths.system_apps.join(format!("{browser}.desktop"))
    }

    /// The browsers from `names` that have a system `.desktop` file.
    pub fn installed(&self, names: &[String]) -> Vec<String> {
        names
            .iter()
            .filter(|n| is_plain_name(n) && self.system_entry(n).exists())
            .cloned()
            .collect()
    }

    /// Auto-resume deadline (unix seconds) while it is still ahead.
    fn deadline(&self) -> Option<u64> {
        let until: u64 = fs::read_to_string(&self.paths.until).ok()?.trim().parse().ok()?;
        (until > unix_now()).then_some(until)
    }

    pub fn status(&self, names: &[String]) -> GateStatus {
        let installed = self.installed(names);
        let blocked: Vec<String> = installed
            .iter()
            .filter(|b| is_our_override(&self.override_path(b)))
            .cloned()
            .collect();

        // Trust the launchers on disk over the state file: a pause is only
        // real when the overrides are actually in place.
        let state = match (self.state_get().as_str(), blocked.is_empty()) {
            ("off", false) => GateState::Off,
            ("off", true) => GateState::OffDrift,
            ("on", true) => GateState::On,
            ("on", false) => GateState::OnDrift,
            _ => GateState::Unknown,
        };

        let deadline = self.deadline();
        GateStatus {
            state,
            blocked,
            installed,
            minutes_left: deadline.map(|until| (until - unix_now()).div_ceil(60)),
            wake_at: deadline.map(|until| {
                chrono::DateTime::<Local>::from(UNIX_EPOCH + Duration::from_secs(until))
                    .format("%H:%M")
                    .to_string()
            }),
        }
    }

    fn write_guard(&self, bin: &str) -> Result<()> {
        if let Some(parent) = self.paths.guard.parent() {
            fs::create_dir_all(parent).context("failed to create browser-gate data dir")?;
        }
        let body = format!(
            "#!/bin/sh\n# Written by browser-gate. Do not edit; rerun 'browser-gate off' instead.\nexec {} _clicked \"$@\"\n",
            shell_quote(bin)
        );
        fs::write(&self.paths.guard, body).context("failed to write guard")?;
        fs::set_permissions(&self.paths.guard, fs::Permissions::from_mode(0o755))
            .context("failed to chmod guard")
    }

    /// Rewrite a system `.desktop` into a paused override: every `Exec=` goes
    /// through the guard and the first `Name=` gets a `(paused)` suffix. The
    /// rest (icon, StartupWMClass, mime types) is kept so taskbar pins and
    /// default-browser handling keep working.
    fn write_override(&self, browser: &str) -> Result<()> {
        let src = self.system_entry(browser);
        let dst = self.override_path(browser);
        let content = fs::read_to_string(&src)
            .with_context(|| format!("failed to read {}", src.display()))?;
        let guard = self.paths.guard.to_string_lossy();

        let mut out = format!("{MARKER}\n");
        let mut named = false;
        for line in content.lines() {
            if line.starts_with("Exec=") {
                out.push_str(&format!("Exec={guard} {browser} %u"));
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
        fs::write(&dst, out).with_context(|| format!("failed to write {}", dst.display()))
    }

    /// Pause `names`. `minutes`: None stays paused until resumed, Some(n)
    /// resumes after n minutes. `keep` leaves already-running browsers open.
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
            "pause requested for: {} {}",
            installed.join(" "),
            minutes.map(|m| format!("({m}m)")).unwrap_or_default()
        ));

        for browser in &installed {
            let dst = self.override_path(browser);
            // Keep a personal override the user already had, so resume can
            // put it back. A plain copy of the system file needs no backup.
            if dst.exists()
                && !is_our_override(&dst)
                && !same_content(&dst, &self.system_entry(browser))
            {
                let backup = dst.with_extension("desktop.browser-gate-backup");
                fs::copy(&dst, &backup)
                    .with_context(|| format!("failed to back up {}", dst.display()))?;
                self.log(&format!("backed up existing override: {}", backup.display()));
            }
            self.write_override(browser)?;
        }

        let _ = fs::remove_file(&self.paths.until);
        if let Some(mins) = minutes.filter(|m| *m > 0) {
            let until = unix_now() + mins * 60;
            fs::write(&self.paths.until, until.to_string())
                .context("failed to write auto-resume deadline")?;
            self.log(&format!("auto-resume in {mins}m"));
            self.spawn_resumer(mins, bin);
        }

        self.state_set("off")?;
        self.refresh_menu_cache();

        if !keep && self.desktop_effects {
            let closed = close_running(names);
            if !closed.is_empty() {
                self.log(&format!("closed running: {}", closed.join(" ")));
            }
        }

        Ok(self.status(names))
    }

    pub fn resume(&self, names: &[String]) -> Result<GateStatus> {
        self.log("resume requested");
        for browser in self.installed(names) {
            let dst = self.override_path(&browser);
            if !is_our_override(&dst) {
                continue;
            }
            fs::remove_file(&dst).with_context(|| format!("failed to remove {}", dst.display()))?;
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

    /// Called by the guard when a paused launcher is clicked.
    pub fn clicked(&self, which: &str, args: &[String]) -> Result<()> {
        // Self-heal: the gate is open but a stale override was clicked.
        if self.state_get() != "off" {
            return self.launch(which, args);
        }

        let status = self.status(&[which.to_string()]);
        let mut msg = match (status.minutes_left, status.wake_at) {
            (Some(left), Some(w)) => {
                format!("Browsers are sleeping for {left} more minutes. Back at {w}!")
            }
            (Some(left), None) => format!("Browsers are sleeping for {left} more minutes."),
            (None, _) => "Browsers are sleeping. A grown-up will wake them up later.".to_string(),
        };
        msg.push_str("\nFor now: games!");

        self.log("clicked while paused");
        if !self.desktop_effects {
            return Ok(());
        }
        chime();
        let _ = Command::new("espeak-ng")
            .args(["-s", "145", "Browsers are sleeping. Time for games!"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        // Auto-dismiss so the notice never sits in front of the child.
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
        if !is_plain_name(which) || !self.system_entry(which).exists() {
            bail!("refusing to launch {which}: it has no system .desktop entry");
        }
        let bin = Path::new(LAUNCH_DIR).join(which);
        if !bin.exists() {
            bail!("{} is not installed", bin.display());
        }
        if !self.desktop_effects {
            return Ok(());
        }
        Command::new(&bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("failed to launch {}", bin.display()))?;
        Ok(())
    }

    /// Auto-resume check, run by the detached sleeper. Resumes once the
    /// deadline has passed, otherwise sleeps again.
    pub fn tick(&self, names: &[String], bin: &str) -> Result<()> {
        let Some(until) = fs::read_to_string(&self.paths.until)
            .ok()
            .and_then(|raw| raw.trim().parse::<u64>().ok())
        else {
            return Ok(());
        };
        let now = unix_now();
        if now >= until {
            self.log("auto-resume fired");
            if self.desktop_effects {
                chime();
            }
            self.resume(names)?;
        } else {
            self.spawn_resumer((until - now).div_ceil(60), bin);
        }
        Ok(())
    }

    /// Detached `sleep; browser-gate _tick`: needs no systemd timer and
    /// survives the shell that started it.
    fn spawn_resumer(&self, minutes: u64, bin: &str) {
        if !self.desktop_effects {
            return;
        }
        let script = format!(
            "sleep {}; exec {} _tick",
            minutes.saturating_mul(60),
            shell_quote(bin)
        );
        let _ = Command::new("setsid")
            .args(["sh", "-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }

    fn refresh_menu_cache(&self) {
        if !self.desktop_effects {
            return;
        }
        for program in ["kbuildsycoca6", "kbuildsycoca5"] {
            let ran = Command::new(program)
                .arg("--noincremental")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok();
            if ran {
                return;
            }
        }
    }
}

/// A browser name usable in a file name and under `/usr/bin`.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && !name.contains('/')
}

/// True when `path` is an override written by the gate.
fn is_our_override(path: &Path) -> bool {
    fs::read_to_string(path)
        .map(|c| c.lines().next().is_some_and(|l| l.contains(MARKER)))
        .unwrap_or(false)
}

fn same_content(a: &Path, b: &Path) -> bool {
    match (fs::read_to_string(a), fs::read_to_string(b)) {
        (Ok(a), Ok(b)) => a.trim() == b.trim(),
        _ => false,
    }
}

/// `pkill -TERM -x` each browser (a graceful close keeps the session).
fn close_running(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| {
            Command::new("pkill")
                .args(["-TERM", "-x", name.as_str()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        })
        .cloned()
        .collect()
}

fn chime() {
    let played = Command::new("canberra-gtk-play")
        .args(["-i", "complete"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !played {
        let _ = Command::new("paplay")
            .arg("/usr/share/sounds/freedesktop/stereo/complete.oga")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '_' | '-' | ':'))
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lct_common::testutil::TempDir;

    fn gate(dir: &TempDir) -> Gate {
        let root = dir.path();
        let system = root.join("usr-share-applications");
        fs::create_dir_all(&system).unwrap();
        for name in ["firefox", "librewolf"] {
            fs::write(
                system.join(format!("{name}.desktop")),
                format!("[Desktop Entry]\nName={name}\nExec=/usr/bin/{name} %u\nIcon={name}\n"),
            )
            .unwrap();
        }
        Gate {
            paths: GatePaths::under(&root.join("config"), &root.join("data"), &system),
            desktop_effects: false,
        }
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pause_writes_overrides_and_resume_removes_them() {
        let dir = TempDir::new("gate-pause");
        let gate = gate(&dir);
        let list = names(&["firefox", "librewolf", "notinstalled"]);

        let status = gate.pause(&list, None, true, "/opt/x/browser-gate").unwrap();
        assert_eq!(status.state, GateState::Off);
        assert_eq!(status.blocked, names(&["firefox", "librewolf"]));
        let written = fs::read_to_string(gate.override_path("firefox")).unwrap();
        assert!(written.starts_with(MARKER));
        assert!(written.contains("Name=firefox (paused)"));
        assert!(written.contains(&format!("Exec={} firefox %u", gate.paths.guard.display())));
        assert!(fs::read_to_string(&gate.paths.guard)
            .unwrap()
            .contains("exec /opt/x/browser-gate _clicked"));

        let status = gate.resume(&list).unwrap();
        assert_eq!(status.state, GateState::On);
        assert!(!gate.override_path("firefox").exists());
    }

    #[test]
    fn existing_user_override_is_backed_up_and_restored() {
        let dir = TempDir::new("gate-backup");
        let gate = gate(&dir);
        let list = names(&["firefox"]);
        fs::create_dir_all(&gate.paths.apps).unwrap();
        fs::write(gate.override_path("firefox"), "[Desktop Entry]\nName=Mine\n").unwrap();

        gate.pause(&list, None, true, "browser-gate").unwrap();
        // Pausing twice must not back up our own override over the user's.
        gate.pause(&list, None, true, "browser-gate").unwrap();
        gate.resume(&list).unwrap();
        assert_eq!(
            fs::read_to_string(gate.override_path("firefox")).unwrap(),
            "[Desktop Entry]\nName=Mine\n"
        );
    }

    #[test]
    fn timed_pause_reports_minutes_and_wake_time() {
        let dir = TempDir::new("gate-timed");
        let gate = gate(&dir);
        let status = gate.pause(&names(&["firefox"]), Some(30), true, "bg").unwrap();
        assert_eq!(status.minutes_left, Some(30));
        assert!(status.wake_at.is_some());
        assert!(status.summary().contains("30 min left"));
    }

    #[test]
    fn past_deadline_is_not_reported() {
        // B8: an expired deadline must not show a wake time.
        let dir = TempDir::new("gate-past");
        let gate = gate(&dir);
        gate.pause(&names(&["firefox"]), None, true, "bg").unwrap();
        fs::write(&gate.paths.until, (unix_now() - 60).to_string()).unwrap();
        let status = gate.status(&names(&["firefox"]));
        assert_eq!(status.minutes_left, None);
        assert_eq!(status.wake_at, None);
    }

    #[test]
    fn tick_resumes_after_the_deadline() {
        let dir = TempDir::new("gate-tick");
        let gate = gate(&dir);
        let list = names(&["firefox"]);
        gate.pause(&list, Some(5), true, "bg").unwrap();
        gate.tick(&list, "bg").unwrap();
        assert!(gate.status(&list).is_locked());
        fs::write(&gate.paths.until, (unix_now() - 1).to_string()).unwrap();
        gate.tick(&list, "bg").unwrap();
        assert_eq!(gate.status(&list).state, GateState::On);
    }

    #[test]
    fn toggle_flips_state() {
        let dir = TempDir::new("gate-toggle");
        let gate = gate(&dir);
        let list = names(&["firefox"]);
        assert!(gate.toggle(&list, "bg").unwrap().is_locked());
        assert!(!gate.toggle(&list, "bg").unwrap().is_locked());
    }

    #[test]
    fn self_heal_accepts_any_system_browser_but_not_paths() {
        // B6: a configured browser other than firefox/chromium may self-heal.
        let dir = TempDir::new("gate-launch");
        let gate = gate(&dir);
        let err = gate.launch("librewolf", &[]).unwrap_err().to_string();
        assert!(!err.contains("refusing"), "{err}");
        assert!(gate.launch("../../bin/sh", &[]).is_err());
        assert!(gate
            .launch("unknown", &[])
            .unwrap_err()
            .to_string()
            .contains("refusing"));
    }

    #[test]
    fn shell_quote_handles_spaces_and_quotes() {
        assert_eq!(shell_quote("/usr/bin/browser-gate"), "/usr/bin/browser-gate");
        assert_eq!(shell_quote("/a b/it's"), "'/a b/it'\\''s'");
    }
}
