//! `~/.config/lct/config.toml`, read by the daemon, the TUI and browser-gate.
//!
//! Every key has a serde default so a file written by an older release still
//! loads, and unknown keys from a newer release are ignored.

use std::fs;
use std::path::Path;
use std::time::Duration;

use chrono::{Local, NaiveDate};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;

/// Bump when the on-disk layout changes in a way that needs migration.
pub const CONFIG_VERSION: u32 = 1;
pub const MAX_DAILY_MINUTES: u64 = 24 * 60;
pub const DEFAULT_DAILY_HOURS: u64 = 5;
pub const DEFAULT_GRACE_SECONDS: u64 = 5;
pub const DEFAULT_MIN_GRACE_SECONDS: u64 = 2;
pub const DEFAULT_RECOVERY_SECONDS: u64 = 60;
pub const DEFAULT_MAX_STINT_MINUTES: u64 = 120;
pub const DEFAULT_MIN_BREAK_MINUTES: u64 = 60;
pub const DEFAULT_BROWSER_QUICK_MINUTES: u64 = 5;
/// The browser list when the config has none. A config that lists browsers
/// keeps its own list: new browsers are never added to it silently.
pub const DEFAULT_BROWSERS: [&str; 4] = crate::browsers::DEFAULT_NAMES;

fn default_config_version() -> u32 {
    CONFIG_VERSION
}
fn default_daily_hours() -> u64 {
    DEFAULT_DAILY_HOURS
}
fn default_reset_mode() -> String {
    "midnight".to_string()
}
fn default_true() -> bool {
    true
}
fn default_overlay_position() -> String {
    "bottom-right".to_string()
}
fn default_grace_seconds() -> u64 {
    DEFAULT_GRACE_SECONDS
}
fn default_min_grace_seconds() -> u64 {
    DEFAULT_MIN_GRACE_SECONDS
}
fn default_recovery_seconds() -> u64 {
    DEFAULT_RECOVERY_SECONDS
}
fn default_max_stint_minutes() -> u64 {
    DEFAULT_MAX_STINT_MINUTES
}
fn default_min_break_minutes() -> u64 {
    DEFAULT_MIN_BREAK_MINUTES
}
fn default_browser_mode() -> String {
    "off".to_string()
}
pub fn default_browser_names() -> Vec<String> {
    DEFAULT_BROWSERS.iter().map(|s| s.to_string()).collect()
}
fn default_browser_quick_minutes() -> u64 {
    DEFAULT_BROWSER_QUICK_MINUTES
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    #[serde(default = "default_config_version")]
    pub version: u32,
    #[serde(default)]
    pub time: TimeConfig,
    #[serde(default)]
    pub reset: ResetConfig,
    #[serde(default)]
    pub overlay: OverlayConfig,
    #[serde(default)]
    pub audio: AudioConfig,
    #[serde(default)]
    pub lock: LockConfig,
    #[serde(default)]
    pub stint: StintConfig,
    #[serde(default)]
    pub browsers: BrowserConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: CONFIG_VERSION,
            time: TimeConfig::default(),
            reset: ResetConfig::default(),
            overlay: OverlayConfig::default(),
            audio: AudioConfig::default(),
            lock: LockConfig::default(),
            stint: StintConfig::default(),
            browsers: BrowserConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeConfig {
    #[serde(default = "default_daily_hours")]
    pub daily_hours: u64,
    #[serde(default)]
    pub daily_minutes: u64,
    /// Optional "HH:MM" (local). Before this time the machine is on break.
    #[serde(default)]
    pub earliest_start: Option<String>,
}

impl Default for TimeConfig {
    fn default() -> Self {
        Self {
            daily_hours: DEFAULT_DAILY_HOURS,
            daily_minutes: 0,
            earliest_start: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResetConfig {
    /// Only "midnight" exists today; kept so the file format can grow.
    #[serde(default = "default_reset_mode")]
    pub mode: String,
}

impl Default for ResetConfig {
    fn default() -> Self {
        Self {
            mode: default_reset_mode(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverlayConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_overlay_position")]
    pub position: String,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            position: default_overlay_position(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockConfig {
    #[serde(default = "default_grace_seconds")]
    pub grace_seconds: u64,
    #[serde(default)]
    pub decline_enabled: bool,
    #[serde(default = "default_min_grace_seconds")]
    pub min_grace_seconds: u64,
    #[serde(default = "default_recovery_seconds")]
    pub recovery_seconds: u64,
}

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            grace_seconds: DEFAULT_GRACE_SECONDS,
            decline_enabled: false,
            min_grace_seconds: DEFAULT_MIN_GRACE_SECONDS,
            recovery_seconds: DEFAULT_RECOVERY_SECONDS,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StintConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_max_stint_minutes")]
    pub max_stint_minutes: u64,
    #[serde(default = "default_min_break_minutes")]
    pub min_break_minutes: u64,
}

impl Default for StintConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            max_stint_minutes: DEFAULT_MAX_STINT_MINUTES,
            min_break_minutes: DEFAULT_MIN_BREAK_MINUTES,
        }
    }
}

/// Automatic browser pause/resume (browser-gate).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserConfig {
    #[serde(default)]
    pub enabled: bool,
    /// "off": paused at every login until a parent resumes them.
    /// "on_expiry": paused when the daily timer expires, resumed at reset.
    /// "disabled": never touched automatically.
    #[serde(default = "default_browser_mode")]
    pub mode: String,
    #[serde(default = "default_browser_names")]
    pub names: Vec<String>,
    /// Resume browsers this many minutes after expiry. 0 = stay paused.
    #[serde(default)]
    pub relock_temp_minutes: u64,
    /// Pause browsers while a break is running.
    #[serde(default = "default_true")]
    pub pause_on_break: bool,
    /// Last value used for the TUI's "Pause browsers for N minutes".
    #[serde(default = "default_browser_quick_minutes")]
    pub quick_minutes: u64,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: default_browser_mode(),
            names: default_browser_names(),
            relock_temp_minutes: 0,
            pause_on_break: true,
            quick_minutes: DEFAULT_BROWSER_QUICK_MINUTES,
        }
    }
}

impl Config {
    pub fn daily_seconds(&self) -> u64 {
        self.time
            .daily_hours
            .saturating_mul(60)
            .saturating_add(self.time.daily_minutes)
            .clamp(1, MAX_DAILY_MINUTES)
            * 60
    }

    pub fn max_stint_seconds(&self) -> u64 {
        self.stint.max_stint_minutes.clamp(1, MAX_DAILY_MINUTES) * 60
    }

    pub fn min_break_seconds(&self) -> u64 {
        self.stint.min_break_minutes.clamp(1, MAX_DAILY_MINUTES) * 60
    }

    /// `earliest_start` as seconds since local midnight, or None when unset
    /// or malformed.
    pub fn earliest_start_seconds(&self) -> Option<u64> {
        parse_hhmm(self.time.earliest_start.as_deref()?).ok()
    }

    /// Seconds from now (local time) until the earliest-start gate on `date`,
    /// or None when the gate is unset, malformed or already open.
    pub fn earliest_start_remaining(&self, date: NaiveDate) -> Option<u64> {
        let gate = self.earliest_start_seconds()?;
        let midnight = date.and_hms_opt(0, 0, 0)?;
        let since_midnight = Local::now()
            .naive_local()
            .signed_duration_since(midnight)
            .num_seconds();
        // Before `date` began (clock moved back): the whole gate is ahead.
        let since_midnight = u64::try_from(since_midnight).unwrap_or(0);
        gate.checked_sub(since_midnight)
    }

    /// Relock grace for a declining-grace level: the configured grace halved
    /// once per level, never below the floor. Flat when declining is off.
    pub fn grace_for_level(&self, level: u32) -> Duration {
        if !self.lock.decline_enabled {
            return Duration::from_secs(self.lock.grace_seconds);
        }
        let max = self.lock.grace_seconds as f64;
        let floor = (self.lock.min_grace_seconds as f64).min(max);
        let divisor = 2f64.powi(level.min(40) as i32);
        Duration::from_secs_f64((max / divisor).max(floor))
    }

    /// Parse a config file. Missing keys take defaults; unknown keys are ignored.
    pub fn from_toml(content: &str) -> Result<Self> {
        Ok(toml::from_str(content)?)
    }

    pub fn to_toml(&self) -> Result<String> {
        toml::to_string_pretty(self).context("failed to serialize config")
    }

    /// Read the config, falling back to defaults when it is missing or broken.
    /// Use [`Config::load_and_migrate`] where a broken file should be repaired.
    pub fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(content) => Self::from_toml(&content).unwrap_or_else(|e| {
                eprintln!("Warning: failed to parse {} ({e}); using defaults.", path.display());
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Read the config, or None on any read or parse error. Used for the
    /// daemon's per-second reload, which keeps the last good config instead.
    pub fn try_load(path: &Path) -> Option<Self> {
        Self::from_toml(&fs::read_to_string(path).ok()?).ok()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_atomic(path, self.to_toml()?.as_bytes(), 0o644)
    }

    /// Daemon start-up load: write defaults when there is no file, back up and
    /// reset a file that does not parse, and rewrite the file when it is
    /// missing keys so new sections appear after an upgrade.
    pub fn load_and_migrate(path: &Path) -> Self {
        if !path.exists() {
            let config = Self::default();
            if let Err(e) = config.save(path) {
                eprintln!("lct: failed to write initial config: {e}");
            }
            return config;
        }

        let content = match fs::read_to_string(path) {
            Ok(content) => content,
            Err(e) => {
                eprintln!("lct: failed to read config ({e}); using defaults");
                return Self::default();
            }
        };

        let mut config = match Self::from_toml(&content) {
            Ok(config) => config,
            Err(e) => {
                let backup = path.with_extension("toml.bak");
                eprintln!(
                    "lct: config does not parse ({e}); moved to {} and reset to defaults",
                    backup.display()
                );
                let _ = fs::rename(path, &backup);
                let config = Self::default();
                let _ = config.save(path);
                return config;
            }
        };

        config.version = CONFIG_VERSION;
        match config.to_toml() {
            Ok(normalized) if normalized != content => {
                if let Err(e) = config.save(path) {
                    eprintln!("lct: failed to update config on disk: {e}");
                }
            }
            _ => {}
        }
        config
    }
}

/// Parse "HH:MM" (24-hour) into seconds since midnight.
pub fn parse_hhmm(value: &str) -> Result<u64, &'static str> {
    let (h, m) = value.split_once(':').ok_or("format must be HH:MM")?;
    let h: u64 = h.parse().ok().filter(|h| *h <= 23).ok_or("hours must be 0-23")?;
    let m: u64 = m.parse().ok().filter(|m| *m <= 59).ok_or("minutes must be 0-59")?;
    Ok(h * 3600 + m * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn parse_hhmm_accepts_and_rejects() {
        assert_eq!(parse_hhmm("08:30"), Ok(8 * 3600 + 30 * 60));
        assert_eq!(parse_hhmm("00:00"), Ok(0));
        assert!(parse_hhmm("25:00").is_err());
        assert!(parse_hhmm("8:60").is_err());
        assert!(parse_hhmm("bad").is_err());
        assert!(parse_hhmm("1:2:3").is_err());
    }

    #[test]
    fn quick_minutes_survives_a_daemon_style_migration() {
        // B2: the daemon used to drop TUI-only keys when it rewrote the file.
        let dir = TempDir::new("config-migrate");
        let path = dir.path().join("config.toml");
        fs::write(&path, "[browsers]\nquick_minutes = 17\n").unwrap();
        let config = Config::load_and_migrate(&path);
        assert_eq!(config.browsers.quick_minutes, 17);
        let reread = Config::load(&path);
        assert_eq!(reread.browsers.quick_minutes, 17);
        assert!(fs::read_to_string(&path).unwrap().contains("[stint]"));
    }

    #[test]
    fn broken_config_is_backed_up_and_reset() {
        let dir = TempDir::new("config-broken");
        let path = dir.path().join("config.toml");
        fs::write(&path, "this is = = not toml").unwrap();
        let config = Config::load_and_migrate(&path);
        assert_eq!(config.time.daily_hours, DEFAULT_DAILY_HOURS);
        assert!(path.with_extension("toml.bak").exists());
        assert!(Config::try_load(&path).is_some());
    }

    #[test]
    fn try_load_returns_none_on_garbage() {
        let dir = TempDir::new("config-garbage");
        let path = dir.path().join("config.toml");
        fs::write(&path, "[[[").unwrap();
        assert!(Config::try_load(&path).is_none());
        assert!(Config::try_load(&dir.path().join("missing.toml")).is_none());
    }
}
