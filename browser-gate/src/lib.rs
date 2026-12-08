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
//!
//! The browsers are the ones in [`lct_common::browsers::KNOWN`], named by
//! `.desktop` id. The table gives each one's override name, the process that
//! is closed and the program that is launched (Brave:
//! `brave-browser.desktop`, process `brave`, `/usr/bin/brave`). Other names
//! are skipped.

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use chrono::Local;
use lct_common::browsers::{self, KnownBrowser};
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
    /// Rebuild the KDE menu cache, start the auto-resume sleeper, launch
    /// browsers and play sounds. Off in tests so they touch only temp files.
    pub desktop_effects: bool,
    /// The `pkill` used to close running browsers (resolved through `PATH`),
    /// or None to never close anything. Tests point it at a stand-in.
    pub pkill: Option<PathBuf>,
}

impl Gate {
    pub fn new() -> Result<Self> {
        Ok(Self {
            paths: GatePaths::new()?,
            desktop_effects: true,
            pkill: Some(PathBuf::from("pkill")),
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

    fn override_path(&self, browser: &KnownBrowser) -> PathBuf {
        self.paths.apps.join(format!("{}.desktop", browser.desktop_id))
    }

    fn system_entry(&self, browser: &KnownBrowser) -> PathBuf {
        self.paths
            .system_apps
            .join(format!("{}.desktop", browser.desktop_id))
    }

    /// The known browsers among `names` that have a system `.desktop` file.
    fn installed_browsers(&self, names: &[String]) -> Vec<&'static KnownBrowser> {
        browsers::resolve(names)
            .into_iter()
            .filter(|b| self.system_entry(b).exists())
            .collect()
    }

    /// The `.desktop` ids of [`Gate::installed_browsers`].
    pub fn installed(&self, names: &[String]) -> Vec<String> {
        ids(&self.installed_browsers(names))
    }

    /// Auto-resume deadline (unix seconds) while it is still ahead.
    fn deadline(&self) -> Option<u64> {
        let until: u64 = fs::read_to_string(&self.paths.until).ok()?.trim().parse().ok()?;
        (until > unix_now()).then_some(until)
    }

    pub fn status(&self, names: &[String]) -> GateStatus {
        let installed = self.installed_browsers(names);
        let blocked: Vec<String> = installed
            .iter()
            .filter(|b| is_our_override(&self.override_path(b)))
            .map(|b| b.desktop_id.to_string())
            .collect();
        let installed = ids(&installed);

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
    fn write_override(&self, browser: &KnownBrowser) -> Result<()> {
        let src = self.system_entry(browser);
        let dst = self.override_path(browser);
        let content = fs::read_to_string(&src)
            .with_context(|| format!("failed to read {}", src.display()))?;
        let guard = self.paths.guard.to_string_lossy();

        let mut out = format!("{MARKER}\n");
        let mut named = false;
        for line in content.lines() {
            if line.starts_with("Exec=") {
                out.push_str(&format!("Exec={guard} {} %u", browser.desktop_id));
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
        let installed = self.installed_browsers(names);
        if installed.is_empty() {
            bail!(
                "no configured browser is installed (looked for: {}; known browsers: {})",
                names.join(", "),
                browsers::known_names()
            );
        }
        self.write_guard(bin)?;
        self.log(&format!(
            "pause requested for: {} {}",
            ids(&installed).join(" "),
            minutes.map(|m| format!("({m}m)")).unwrap_or_default()
        ));

        for browser in installed.iter().copied() {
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

        if !keep {
            let closed = self.close_running(&browsers::resolve(names));
            if !closed.is_empty() {
                self.log(&format!("closed running: {}", closed.join(" ")));
            }
        }

        Ok(self.status(names))
    }

    pub fn resume(&self, names: &[String]) -> Result<GateStatus> {
        self.log("resume requested");
        for browser in self.installed_browsers(names) {
            let dst = self.override_path(browser);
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
        let Some(browser) = browsers::find(which).filter(|b| self.system_entry(b).exists()) else {
            bail!("refusing to launch {which}: not a known browser with a system .desktop entry");
        };
        let bin = launcher(browser)?;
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

    /// `pkill -TERM -x` the processes of each browser (a graceful close
    /// keeps the session). The process name comes from the known-browser
    /// table: closing `brave-browser` ends the `brave` process. Returns the
    /// browsers that had something to close.
    fn close_running(&self, list: &[&'static KnownBrowser]) -> Vec<String> {
        let Some(pkill) = &self.pkill else {
            return Vec::new();
        };
        list.iter()
            .filter(|browser| {
                let mut any = false;
                for process in browser.processes {
                    any |= Command::new(pkill)
                        .args(["-TERM", "-x", process])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .is_ok_and(|s| s.success());
                }
                any
            })
            .map(|b| b.desktop_id.to_string())
            .collect()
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

fn ids(list: &[&KnownBrowser]) -> Vec<String> {
    list.iter().map(|b| b.desktop_id.to_string()).collect()
}

/// The program in [`LAUNCH_DIR`] that starts `browser`: the first of its
/// launchers that exists (`brave-browser` starts `/usr/bin/brave`).
fn launcher(browser: &KnownBrowser) -> Result<PathBuf> {
    browser
        .launchers
        .iter()
        .map(|name| Path::new(LAUNCH_DIR).join(name))
        .find(|bin| bin.exists())
        .with_context(|| {
            format!(
                "{} is not installed (looked for {} in {LAUNCH_DIR})",
                browser.desktop_id,
                browser.launchers.join(", ")
            )
        })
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
        fs::write(
            system.join("firefox.desktop"),
            "[Desktop Entry]\nName=Firefox\nExec=/usr/lib/firefox/firefox %u\nIcon=firefox\n",
        )
        .unwrap();
        // Brave the way its Arch package installs it: the menu entry is
        // brave-browser.desktop, the program is brave.
        fs::write(
            system.join("brave-browser.desktop"),
            "[Desktop Entry]\nName=Brave\nStartupWMClass=brave-browser\nTryExec=brave\nExec=brave %U\n\n\
             [Desktop Action new-private-window]\nName=New Incognito Window\nExec=brave --incognito\n",
        )
        .unwrap();
        Gate {
            paths: GatePaths::under(&root.join("config"), &root.join("data"), &system),
            desktop_effects: false,
            pkill: None,
        }
    }

    fn known(id: &str) -> &'static KnownBrowser {
        browsers::find(id).unwrap()
    }

    /// A `pkill` stand-in that only logs its arguments and says "matched"
    /// for the process names in `matches`. Nothing real is ever signalled.
    fn fake_pkill(dir: &TempDir, matches: &[&str]) -> (PathBuf, PathBuf) {
        let script = dir.path().join("fake-pkill");
        let log = dir.path().join("pkill.log");
        let names = matches.join(" ");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{}'\nfor n in {names}; do [ \"$3\" = \"$n\" ] && exit 0; done\nexit 1\n",
                log.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        (script, log)
    }

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn pause_writes_overrides_and_resume_removes_them() {
        let dir = TempDir::new("gate-pause");
        let gate = gate(&dir);
        // chromium is known but not installed here; librewolf is not known.
        let list = names(&["firefox", "brave-browser", "chromium", "librewolf"]);

        let status = gate.pause(&list, None, true, "/opt/x/browser-gate").unwrap();
        assert_eq!(status.state, GateState::Off);
        assert_eq!(status.blocked, names(&["firefox", "brave-browser"]));
        assert_eq!(status.installed, names(&["firefox", "brave-browser"]));
        let guard = gate.paths.guard.display().to_string();

        let firefox = fs::read_to_string(gate.override_path(known("firefox"))).unwrap();
        assert!(firefox.starts_with(MARKER));
        assert!(firefox.contains("Name=Firefox (paused)"));
        assert!(firefox.contains(&format!("Exec={guard} firefox %u")));

        let brave = fs::read_to_string(gate.paths.apps.join("brave-browser.desktop")).unwrap();
        assert!(brave.starts_with(MARKER));
        assert!(brave.contains("Name=Brave (paused)"));
        assert!(brave.contains("StartupWMClass=brave-browser"));
        assert_eq!(
            brave.lines().filter(|l| l.starts_with("Exec=")).collect::<Vec<_>>(),
            [format!("Exec={guard} brave-browser %u"), format!("Exec={guard} brave-browser %u")]
        );
        assert!(fs::read_to_string(&gate.paths.guard)
            .unwrap()
            .contains("exec /opt/x/browser-gate _clicked"));
        assert!(!gate.paths.apps.join("librewolf.desktop").exists());

        let status = gate.resume(&list).unwrap();
        assert_eq!(status.state, GateState::On);
        assert!(!gate.paths.apps.join("firefox.desktop").exists());
        assert!(!gate.paths.apps.join("brave-browser.desktop").exists());
    }

    #[test]
    fn a_list_with_no_known_installed_browser_is_refused() {
        let dir = TempDir::new("gate-none");
        let gate = gate(&dir);
        let err = gate
            .pause(&names(&["brave", "librewolf"]), None, true, "bg")
            .unwrap_err()
            .to_string();
        assert!(err.contains("known browsers: firefox chromium google-chrome brave-browser"), "{err}");
    }

    #[test]
    fn closing_signals_each_browsers_real_process() {
        let dir = TempDir::new("gate-close");
        let mut gate = gate(&dir);
        let (pkill, log) = fake_pkill(&dir, &["brave"]);
        gate.pkill = Some(pkill);

        gate.pause(&names(&["firefox", "brave-browser", "google-chrome", "librewolf"]), None, false, "bg")
            .unwrap();
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(calls, "-TERM -x firefox\n-TERM -x brave\n-TERM -x chrome\n");
        let gate_log = fs::read_to_string(&gate.paths.log).unwrap();
        assert!(gate_log.contains("closed running: brave-browser"), "{gate_log}");
    }

    #[test]
    fn keep_closes_nothing() {
        let dir = TempDir::new("gate-keep");
        let mut gate = gate(&dir);
        let (pkill, log) = fake_pkill(&dir, &["brave"]);
        gate.pkill = Some(pkill);
        gate.pause(&names(&["brave-browser"]), None, true, "bg").unwrap();
        assert!(!log.exists());
    }

    #[test]
    fn existing_user_override_is_backed_up_and_restored() {
        let dir = TempDir::new("gate-backup");
        let gate = gate(&dir);
        let list = names(&["brave-browser"]);
        let path = gate.paths.apps.join("brave-browser.desktop");
        fs::create_dir_all(&gate.paths.apps).unwrap();
        fs::write(&path, "[Desktop Entry]\nName=Mine\n").unwrap();

        gate.pause(&list, None, true, "browser-gate").unwrap();
        // Pausing twice must not back up our own override over the user's.
        gate.pause(&list, None, true, "browser-gate").unwrap();
        gate.resume(&list).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "[Desktop Entry]\nName=Mine\n");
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
        let list = names(&["firefox", "brave-browser"]);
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
        let list = names(&["brave-browser"]);
        assert!(gate.toggle(&list, "bg").unwrap().is_locked());
        assert!(!gate.toggle(&list, "bg").unwrap().is_locked());
    }

    #[test]
    fn self_heal_launches_only_known_installed_browsers() {
        let dir = TempDir::new("gate-launch");
        let gate = gate(&dir);
        for refused in ["librewolf", "../../bin/sh", "chromium", "brave"] {
            let err = gate.launch(refused, &[]).unwrap_err().to_string();
            assert!(err.contains("refusing"), "{refused}: {err}");
        }
        // Known and installed: launched from its own program in /usr/bin
        // (which may or may not exist on the test machine).
        if let Err(e) = gate.launch("brave-browser", &[]) {
            let e = e.to_string();
            assert!(e.contains("looked for brave, brave-browser in /usr/bin"), "{e}");
        }
    }

    /// A config.toml as v6 wrote it (explicit browser list, no Brave) loads
    /// under v7 unchanged and its browsers pause and resume.
    #[test]
    fn a_v6_config_loads_and_runs() {
        use lct_common::config::Config;
        let dir = TempDir::new("gate-v6-config");
        let file = dir.path().join("config.toml");
        fs::write(
            &file,
            "version = 1\n\n[time]\ndaily_hours = 5\ndaily_minutes = 0\n\n[reset]\nmode = \"midnight\"\n\n\
             [overlay]\nenabled = true\nposition = \"bottom-right\"\n\n[audio]\nenabled = true\n\n\
             [lock]\ngrace_seconds = 5\ndecline_enabled = false\nmin_grace_seconds = 2\nrecovery_seconds = 60\n\n\
             [stint]\nenabled = false\nmax_stint_minutes = 120\nmin_break_minutes = 60\n\n\
             [browsers]\nenabled = true\nmode = \"off\"\nnames = [\"firefox\", \"chromium\"]\n\
             relock_temp_minutes = 0\npause_on_break = true\nquick_minutes = 5\n",
        )
        .unwrap();
        let config = Config::load_and_migrate(&file);
        assert!(!file.with_extension("toml.bak").exists(), "the v6 config was rejected");
        assert_eq!(config.browsers.names, names(&["firefox", "chromium"]));
        assert!(config.browsers.enabled);

        let gate = gate(&dir);
        let status = gate.pause(&config.browsers.names, None, true, "bg").unwrap();
        assert_eq!(status.blocked, names(&["firefox"]));
        assert!(gate.resume(&config.browsers.names).unwrap().blocked.is_empty());
    }

    #[test]
    fn shell_quote_handles_spaces_and_quotes() {
        assert_eq!(shell_quote("/usr/bin/browser-gate"), "/usr/bin/browser-gate");
        assert_eq!(shell_quote("/a b/it's"), "'/a b/it'\\''s'");
    }
}
