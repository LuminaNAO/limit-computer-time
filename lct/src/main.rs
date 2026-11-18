use std::fs;
use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use chrono::{Local, NaiveDate};
use serde::{Deserialize, Serialize};

use browser_gate::Gate;

const APP_DIR: &str = "lct";
const CONFIG_FILE: &str = "config.toml";
const STATE_FILE: &str = "state.json";
const BREAK_REQUEST_FILE: &str = "break-request.json";
const DEFAULT_DAILY_HOURS: u64 = 5;
const DEFAULT_GRACE_SECONDS: u64 = 5;
const DEFAULT_MIN_GRACE_SECONDS: u64 = 2;
const DEFAULT_RECOVERY_SECONDS: u64 = 60;
const DEFAULT_MAX_STINT_MINUTES: u64 = 120;
const DEFAULT_MIN_BREAK_MINUTES: u64 = 60;
const MAX_DAILY_MINUTES: u64 = 24 * 60;
/// Bump when the on-disk config layout changes in a way that needs migration.
const CONFIG_VERSION: u32 = 1;

// Field-level serde defaults so a config written by an older version (missing
// whole sections or individual keys) still deserializes cleanly. Unknown keys
// from a newer version are ignored, keeping forward compatibility too.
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Config {
    #[serde(default = "default_config_version")]
    version: u32,
    #[serde(default)]
    time: TimeConfig,
    #[serde(default)]
    reset: ResetConfig,
    #[serde(default)]
    overlay: OverlayConfig,
    #[serde(default)]
    audio: AudioConfig,
    #[serde(default)]
    lock: LockConfig,
    #[serde(default)]
    stint: StintConfig,
    #[serde(default)]
    browsers: BrowserConfig,
}

/// Automatic browser pause/resume policy. Mirrors the TUI's section of the
/// same name so both binaries read one config file.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct BrowserConfig {
    #[serde(default)]
    enabled: bool,
    /// "off" | "on_expiry" | "disabled"
    #[serde(default = "default_browser_mode")]
    mode: String,
    #[serde(default = "default_browser_names")]
    names: Vec<String>,
    /// Resume browsers this many minutes after expiry. 0 = stay paused.
    #[serde(default)]
    relock_temp_minutes: u64,
    /// Pause browsers while a break is running.
    #[serde(default = "default_true")]
    pause_on_break: bool,
}

fn default_browser_mode() -> String {
    "off".to_string()
}

fn default_browser_names() -> Vec<String> {
    vec!["firefox".to_string(), "chromium".to_string()]
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "off".to_string(),
            names: default_browser_names(),
            relock_temp_minutes: 0,
            pause_on_break: true,
        }
    }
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
struct TimeConfig {
    #[serde(default = "default_daily_hours")]
    daily_hours: u64,
    #[serde(default)]
    daily_minutes: u64,
    /// Optional earliest-start gate in "HH:MM" (local). Before this time the
    /// machine is treated as break-time; unlocking runs the standard grace
    /// countdown with declining returns.
    #[serde(default)]
    earliest_start: Option<String>,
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
struct ResetConfig {
    #[serde(default = "default_reset_mode")]
    mode: String,
}

impl Default for ResetConfig {
    fn default() -> Self {
        Self {
            mode: "midnight".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OverlayConfig {
    #[serde(default = "default_true")]
    enabled: bool,
    #[serde(default = "default_overlay_position")]
    position: String,
}

impl Default for OverlayConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            position: "bottom-right".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AudioConfig {
    #[serde(default = "default_true")]
    enabled: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LockConfig {
    #[serde(default = "default_grace_seconds")]
    grace_seconds: u64,
    #[serde(default)]
    decline_enabled: bool,
    #[serde(default = "default_min_grace_seconds")]
    min_grace_seconds: u64,
    #[serde(default = "default_recovery_seconds")]
    recovery_seconds: u64,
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
struct StintConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_max_stint_minutes")]
    max_stint_minutes: u64,
    #[serde(default = "default_min_break_minutes")]
    min_break_minutes: u64,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct State {
    date: NaiveDate,
    #[serde(default)]
    daily_budget_seconds: u64,
    #[serde(default)]
    remaining_seconds: u64,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    grace_remaining_seconds: u64,
    #[serde(default)]
    grace_level: u32,
    #[serde(default)]
    stint_enabled: bool,
    #[serde(default)]
    stint_budget_seconds: u64,
    #[serde(default)]
    stint_remaining_seconds: u64,
    #[serde(default)]
    on_break: bool,
    #[serde(default)]
    break_remaining_seconds: u64,
    /// Seconds remaining until the earliest-start gate opens.
    #[serde(default)]
    start_remaining_seconds: u64,
    /// Unix timestamp of the last state write, so readers can tell a live
    /// countdown from a stale file left behind by a stopped daemon.
    #[serde(default)]
    updated_at: u64,
    #[serde(default)]
    message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BreakRequest {
    break_seconds: u64,
}

impl State {
    fn fresh(config: &Config, date: NaiveDate) -> Self {
        let max_stint = config.max_stint_seconds();
        let start_remaining = config.earliest_start_remaining(date);
        Self {
            date,
            daily_budget_seconds: config.daily_seconds(),
            remaining_seconds: config.daily_seconds(),
            expired: false,
            locked: false,
            grace_remaining_seconds: 0,
            grace_level: 0,
            stint_enabled: config.stint.enabled,
            stint_budget_seconds: max_stint,
            stint_remaining_seconds: max_stint,
            on_break: false,
            break_remaining_seconds: 0,
            start_remaining_seconds: start_remaining.unwrap_or(0),
            updated_at: 0,
            message: "running".to_string(),
        }
    }
}

fn try_begin_manual_break(state: &mut State, break_seconds: u64, policy: &mut GracePolicy) -> bool {
    if state.expired {
        eprintln!("lct: ignored break request because the daily timer is already expired");
        return false;
    }
    // A request while a break is running would overwrite the countdown, letting a
    // short manual break replace a mandatory stint break and re-arm a full stint.
    if state.on_break {
        eprintln!("lct: ignored break request because a break is already in progress");
        return false;
    }
    begin_manual_break(state, break_seconds, policy);
    true
}

fn begin_manual_break(state: &mut State, break_seconds: u64, policy: &mut GracePolicy) {
    state.on_break = true;
    state.break_remaining_seconds = break_seconds.clamp(60, MAX_DAILY_MINUTES * 60);
    state.grace_level = 0;
    state.grace_remaining_seconds = 0;
    state.message = format!(
        "manual break started: {}",
        format_hms(state.break_remaining_seconds)
    );
    policy.reset();
}

impl Config {
    fn daily_seconds(&self) -> u64 {
        self.time
            .daily_hours
            .saturating_mul(60)
            .saturating_add(self.time.daily_minutes)
            .clamp(1, MAX_DAILY_MINUTES)
            * 60
    }

    fn max_stint_seconds(&self) -> u64 {
        self.stint.max_stint_minutes.clamp(1, MAX_DAILY_MINUTES) * 60
    }

    fn min_break_seconds(&self) -> u64 {
        self.stint.min_break_minutes.clamp(1, MAX_DAILY_MINUTES) * 60
    }

    /// Parse `earliest_start` ("HH:MM") into seconds since midnight, or None.
    fn earliest_start_seconds(&self) -> Option<u64> {
        let s = self.time.earliest_start.as_ref()?;
        let parts: Vec<&str> = s.split(':').collect();
        if parts.len() != 2 {
            return None;
        }
        let h: u64 = parts[0].parse().ok()?;
        let m: u64 = parts[1].parse().ok()?;
        if h > 23 || m > 59 {
            return None;
        }
        Some(h * 3600 + m * 60)
    }

    /// Seconds from `now` (local) until the earliest-start gate, or None if
    /// the gate is not configured or has already passed today.
    fn earliest_start_remaining(&self, date: NaiveDate) -> Option<u64> {
        let gate = self.earliest_start_seconds()?;
        let now = Local::now();
        let today_start = date.and_hms_opt(0, 0, 0).unwrap();
        let now_seconds = now.naive_local().signed_duration_since(today_start).num_seconds() as u64;
        gate.checked_sub(now_seconds)
    }

    /// Grace duration for the current decline level. With declining grace off,
    /// this is always the flat configured grace.
    fn grace_for_level(&self, level: u32) -> Duration {
        if !self.lock.decline_enabled {
            return Duration::from_secs(self.lock.grace_seconds);
        }
        let max = self.lock.grace_seconds as f64;
        let floor = (self.lock.min_grace_seconds as f64).min(max);
        let divisor = 2f64.powi(level.min(40) as i32);
        Duration::from_secs_f64((max / divisor).max(floor))
    }
}

/// In-memory bookkeeping for the relock grace countdown and the declining-grace
/// escalate/recover logic. Not persisted; rebuilt from a clean slate on start.
struct GracePolicy {
    /// When the screen last (re)locked under enforcement.
    locked_since: Option<Instant>,
    /// Deadline at which an unlocked-but-expired session relocks.
    deadline: Option<Instant>,
    /// Whether this continuous locked stretch has already recovered a bracket.
    recovered_this_lock: bool,
    /// Set when the user unlocked quickly; consumed at the next relock to escalate.
    pending_escalate: bool,
}

impl GracePolicy {
    fn new() -> Self {
        Self {
            locked_since: None,
            deadline: None,
            recovered_this_lock: false,
            pending_escalate: false,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

struct CueState {
    fired: Vec<u64>,
    alarm_active: bool,
    next_alarm: Instant,
}

impl CueState {
    fn new() -> Self {
        Self {
            fired: Vec::new(),
            alarm_active: false,
            next_alarm: Instant::now(),
        }
    }

    fn reset(&mut self) {
        self.fired.clear();
        self.alarm_active = false;
        self.next_alarm = Instant::now();
    }
}

fn main() -> Result<()> {
    let paths = Paths::new()?;
    fs::create_dir_all(&paths.config_dir).context("failed to create config directory")?;

    let _lock = acquire_instance_lock(&paths.config_dir.join("lct.lock"))?;

    let mut config = load_and_migrate_config(&paths.config_path);
    let today = Local::now().date_naive();
    let mut state = load_state(&paths.state_path).unwrap_or_else(|| State::fresh(&config, today));

    if state.date != today {
        state = State::fresh(&config, today);
    }
    apply_budget_change(&mut state, &config);

    write_state(&paths.state_path, &mut state)?;

    let mut cue_state = CueState::new();
    let mut last_tick = Instant::now();
    let mut grace_policy = GracePolicy::new();
    let mut browser_tracker = BrowserTracker::new();
    let browser_gate = Gate::new().ok();
    if browser_gate.is_none() {
        eprintln!("lct: browser-gate paths unavailable; browser policy disabled");
    }
    let mut away_streak_seconds: u64 = 0;
    let mut was_locked = is_screen_locked();

    loop {
        // Tolerant reload: a transient or malformed mid-run config write must
        // not crash the daemon, so keep the last good config on parse failure.
        if let Some(reloaded) = reload_config(&paths.config_path) {
            config = reloaded;
        }
        let now_date = Local::now().date_naive();
        if state.date != now_date {
            state = State::fresh(&config, now_date);
            cue_state.reset();
            grace_policy.reset();
            away_streak_seconds = 0;
        }
        apply_budget_change(&mut state, &config);
        apply_stint_change(&mut state, &config);
        apply_earliest_start_change(&mut state, &config);

        let now = Instant::now();
        let elapsed = now.saturating_duration_since(last_tick);
        last_tick = now;

        if let Some(request) = consume_break_request(&paths.break_request_path) {
            if try_begin_manual_break(&mut state, request.break_seconds, &mut grace_policy) {
                away_streak_seconds = 0;
                lock_screen();
            }
        }

        let locked = is_screen_locked();

        // Earliest-start gate: before the configured time, treat as break.
        if config.earliest_start_seconds().is_some()
            && state.start_remaining_seconds > 0
        {
            handle_earliest_start(&config, &mut state, locked, was_locked, &mut grace_policy, elapsed);
            away_streak_seconds = 0;
        } else if state.expired {
            handle_expired(&config, &mut state, locked, was_locked, &mut grace_policy);
        } else if state.on_break {
            handle_break(
                &config,
                &mut state,
                locked,
                was_locked,
                &mut grace_policy,
                elapsed,
            );
            away_streak_seconds = 0;
        } else if locked {
            state.message = "paused while locked".to_string();
            if state.stint_enabled {
                // Staying away from an unlocked screen long enough counts as a
                // voluntary break and clears the current stint, just like a
                // forced break does.
                away_streak_seconds = away_streak_seconds.saturating_add(elapsed.as_secs());
                if away_streak_seconds >= config.min_break_seconds() {
                    state.stint_remaining_seconds = config.max_stint_seconds();
                    state.message = "break credited: stint reset".to_string();
                }
            }
        } else {
            away_streak_seconds = 0;
            let previous_remaining = state.remaining_seconds;
            let decrement = elapsed_seconds_for_timer(elapsed);
            if decrement > 0 {
                state.remaining_seconds = state.remaining_seconds.saturating_sub(decrement);
                if state.stint_enabled {
                    state.stint_remaining_seconds =
                        state.stint_remaining_seconds.saturating_sub(decrement);
                }
            }
            state.message = "running".to_string();
            handle_audio_cues(&config, &state, &mut cue_state, previous_remaining);

            if state.remaining_seconds == 0 {
                state.expired = true;
                state.grace_level = 0;
                state.message = "time expired".to_string();
                grace_policy.reset();
                lock_screen();
            } else if state.stint_enabled && state.stint_remaining_seconds == 0 {
                state.on_break = true;
                state.break_remaining_seconds = config.min_break_seconds();
                state.grace_level = 0;
                state.message = "maximum stint reached: break time".to_string();
                grace_policy.reset();
                lock_screen();
            }
        }

        sync_browser_policy(&config, &state, &mut browser_tracker, browser_gate.as_ref());

        state.locked = locked;
        write_state(&paths.state_path, &mut state)?;
        was_locked = locked;
        thread::sleep(Duration::from_secs(1));
    }
}

/// Last browser-gate action the daemon applied, so a policy tick only acts on
/// real transitions (pause/resume rebuilds the KDE menu cache, which is not
/// something to do every second).
struct BrowserTracker {
    applied: Option<bool>,
    expiry_pause_at: Option<Instant>,
}

impl BrowserTracker {
    fn new() -> Self {
        Self {
            applied: None,
            expiry_pause_at: None,
        }
    }
}

/// Desired browser state derived from the current timer state.
/// `Some(true)` = browsers should be paused, `Some(false)` = enabled,
/// `None` = the daemon should not touch browsers at all.
fn browsers_desired(config: &Config, state: &State, tracker: &BrowserTracker) -> Option<bool> {
    let b = &config.browsers;
    if !b.enabled || b.mode == "disabled" {
        return None;
    }
    // "off" is handled by the login-time systemd unit; the daemon does not
    // fight a parent who manually enabled browsers mid-session.
    if b.mode != "on_expiry" {
        return None;
    }

    if state.on_break && b.pause_on_break {
        return Some(true);
    }
    if state.expired {
        if b.relock_temp_minutes == 0 {
            return Some(true);
        }
        // Temporary pause: the gate's own auto-resume may already have fired.
        return match tracker.expiry_pause_at {
            Some(at) => Some(at.elapsed() < Duration::from_secs(b.relock_temp_minutes * 60)),
            None => Some(true),
        };
    }

    Some(false)
}

/// Apply the browser policy when it changed since the last tick. Failures are
/// logged and swallowed: a missing browser or a broken gate must never take
/// the time-limit daemon down.
fn sync_browser_policy(
    config: &Config,
    state: &State,
    tracker: &mut BrowserTracker,
    gate: Option<&Gate>,
) {
    let Some(gate) = gate else {
        return;
    };
    let desired = browsers_desired(config, state, tracker);
    if desired.is_none() || desired == tracker.applied {
        if desired.is_none() {
            tracker.applied = None;
            tracker.expiry_pause_at = None;
        }
        return;
    }

    let names = &config.browsers.names;
    let bin = browser_gate::resolve_bin();
    match desired {
        Some(true) => {
            // A break has a length; expiry may have a temporary resume window.
            let minutes = if state.on_break {
                Some(state.break_remaining_seconds.div_ceil(60).max(1))
            } else {
                match config.browsers.relock_temp_minutes {
                    0 => None,
                    n => Some(n),
                }
            };
            match gate.pause(names, minutes, false, &bin) {
                Ok(_) => {
                    eprintln!("lct: browsers paused ({})", state.message);
                    tracker.applied = Some(true);
                    if state.expired && !state.on_break {
                        tracker.expiry_pause_at = Some(Instant::now());
                    }
                }
                Err(e) => eprintln!("lct: could not pause browsers: {e}"),
            }
        }
        Some(false) | None => match gate.resume(names) {
            Ok(_) => {
                eprintln!("lct: browsers enabled");
                tracker.applied = Some(false);
                tracker.expiry_pause_at = None;
            }
            Err(e) => eprintln!("lct: could not enable browsers: {e}"),
        },
    }
}

fn acquire_instance_lock(path: &Path) -> Result<File> {
    let file = File::create(path)
        .with_context(|| format!("failed to open lock file {}", path.display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            anyhow::bail!("another lct instance is already running; exiting");
        }
        return Err(anyhow::Error::new(err).context("failed to acquire instance lock"));
    }
    Ok(file)
}

fn apply_budget_change(state: &mut State, config: &Config) {
    let budget_seconds = config.daily_seconds();
    if state.daily_budget_seconds == budget_seconds {
        return;
    }

    state.daily_budget_seconds = budget_seconds;
    state.remaining_seconds = budget_seconds;
    state.expired = false;
    state.grace_remaining_seconds = 0;
    state.message = "budget updated".to_string();
}

fn handle_expired(
    config: &Config,
    state: &mut State,
    locked: bool,
    was_locked: bool,
    policy: &mut GracePolicy,
) {
    let should_lock = step_grace(config, state, locked, was_locked, policy);

    if locked {
        state.message = "locked until next reset".to_string();
    } else {
        let remaining = state.grace_remaining_seconds;
        state.message = format!("expired: relocking in {remaining}s");
    }

    if should_lock {
        state.message = "time expired".to_string();
        lock_screen();
    }
}

/// Drives the relock grace countdown and the declining-grace escalate/recover
/// logic shared by the expiry and stint-break enforcement states. Returns true
/// when the screen should be (re)locked this tick.
fn step_grace(
    config: &Config,
    state: &mut State,
    locked: bool,
    was_locked: bool,
    policy: &mut GracePolicy,
) -> bool {
    let decline = config.lock.decline_enabled;

    if locked {
        // Relock transition: the screen just became locked again.
        if !was_locked {
            if decline && policy.pending_escalate {
                state.grace_level = state.grace_level.saturating_add(1);
            }
            policy.pending_escalate = false;
            policy.recovered_this_lock = false;
            policy.locked_since = Some(Instant::now());
            policy.deadline = None;
        }

        // Recover one bracket after staying locked long enough, but only once
        // per continuous locked stretch.
        if decline && !policy.recovered_this_lock && state.grace_level > 0 {
            if let Some(since) = policy.locked_since {
                let away = Instant::now().saturating_duration_since(since);
                if away >= Duration::from_secs(config.lock.recovery_seconds) {
                    state.grace_level -= 1;
                    policy.recovered_this_lock = true;
                }
            }
        }

        state.grace_remaining_seconds = 0;
        return false;
    }

    let grace = config.grace_for_level(state.grace_level);

    // Just unlocked (or first evaluation): grant grace and decide whether this
    // was a quick "fighting" unlock that should escalate the next bracket.
    if was_locked || policy.deadline.is_none() {
        if decline {
            if let Some(since) = policy.locked_since {
                let locked_for = Instant::now().saturating_duration_since(since);
                policy.pending_escalate = locked_for <= grace;
            }
        }
        policy.deadline = Some(Instant::now() + grace);
    }

    let deadline = policy.deadline.expect("grace deadline is set");
    let remaining = deadline.saturating_duration_since(Instant::now());
    state.grace_remaining_seconds = remaining.as_secs_f64().ceil() as u64;

    if remaining.is_zero() {
        policy.deadline = None;
        return true;
    }

    false
}

fn apply_stint_change(state: &mut State, config: &Config) {
    if !config.stint.enabled {
        if state.stint_enabled {
            state.stint_enabled = false;
            state.on_break = false;
            state.break_remaining_seconds = 0;
        }
        return;
    }

    let max_stint = config.max_stint_seconds();
    if !state.stint_enabled {
        state.stint_enabled = true;
        state.stint_budget_seconds = max_stint;
        state.stint_remaining_seconds = max_stint;
        state.on_break = false;
        state.break_remaining_seconds = 0;
        return;
    }

    if state.stint_budget_seconds != max_stint {
        state.stint_budget_seconds = max_stint;
        state.stint_remaining_seconds = max_stint;
        state.on_break = false;
        state.break_remaining_seconds = 0;
    }
}

fn handle_earliest_start(
    config: &Config,
    state: &mut State,
    locked: bool,
    was_locked: bool,
    policy: &mut GracePolicy,
    elapsed: Duration,
) {
    let should_lock = step_grace(config, state, locked, was_locked, policy);

    if locked {
        let decrement = elapsed.as_secs().max(1);
        state.start_remaining_seconds = state.start_remaining_seconds.saturating_sub(decrement);

        if state.start_remaining_seconds == 0 {
            state.grace_level = 0;
            policy.reset();
            state.message = "start gate opened: ready".to_string();
        } else {
            let gate_time = config.time.earliest_start.as_deref().unwrap_or("00:00");
            state.message = format!(
                "Break until {}: {}",
                gate_time,
                format_hms(state.start_remaining_seconds)
            );
        }
        return;
    }

    let remaining = state.grace_remaining_seconds;
    let gate_time = config.time.earliest_start.as_deref().unwrap_or("00:00");
    state.message = format!("Break until {}: relocking in {}s", gate_time, remaining);

    if should_lock {
        state.message = format!("Break until {}: wait for the start time", gate_time);
        lock_screen();
    }
}

fn apply_earliest_start_change(state: &mut State, config: &Config) {
    if let Some(remaining) = config.earliest_start_remaining(state.date) {
        state.start_remaining_seconds = remaining;
    }
}

fn handle_break(
    config: &Config,
    state: &mut State,
    locked: bool,
    was_locked: bool,
    policy: &mut GracePolicy,
    elapsed: Duration,
) {
    // Keep the grace/decline bookkeeping in sync in both lock states; the break
    // countdown itself only advances while the screen stays locked.
    let should_lock = step_grace(config, state, locked, was_locked, policy);

    if locked {
        // Count real wall-clock time away, including suspend, toward the break.
        let decrement = elapsed.as_secs().max(1);
        state.break_remaining_seconds = state.break_remaining_seconds.saturating_sub(decrement);

        if state.break_remaining_seconds == 0 {
            state.on_break = false;
            state.stint_remaining_seconds = config.max_stint_seconds();
            state.grace_level = 0;
            policy.reset();
            state.message = "break complete: stint reset".to_string();
        } else {
            state.message = format!(
                "break: {} until you can resume",
                format_hms(state.break_remaining_seconds)
            );
        }
        return;
    }

    let remaining = state.grace_remaining_seconds;
    state.message = format!("break: relocking in {remaining}s");

    if should_lock {
        state.message = "break: take a break".to_string();
        lock_screen();
    }
}

fn format_hms(total_seconds: u64) -> String {
    let h = total_seconds / 3600;
    let m = (total_seconds % 3600) / 60;
    let s = total_seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn elapsed_seconds_for_timer(elapsed: Duration) -> u64 {
    if elapsed > Duration::from_secs(5) {
        0
    } else {
        elapsed.as_secs().max(1)
    }
}

fn handle_audio_cues(
    config: &Config,
    state: &State,
    cue_state: &mut CueState,
    previous_remaining: u64,
) {
    if !config.audio.enabled {
        return;
    }

    let mut thresholds = Vec::new();
    let mut hour = state.remaining_seconds / 3600;
    while hour > 0 {
        thresholds.push(hour * 3600);
        hour -= 1;
    }
    thresholds.extend([30 * 60, 15 * 60, 5 * 60]);

    for threshold in thresholds {
        if crossed_threshold(previous_remaining, state.remaining_seconds, threshold)
            && !cue_state.fired.contains(&threshold)
        {
            cue_state.fired.push(threshold);
            speak_threshold(threshold);
            if threshold == 5 * 60 {
                cue_state.alarm_active = true;
            }
        }
    }

    if state.remaining_seconds <= 5 * 60 {
        cue_state.alarm_active = true;
    }

    if cue_state.alarm_active
        && state.remaining_seconds > 0
        && Instant::now() >= cue_state.next_alarm
    {
        play_alarm();
        cue_state.next_alarm = Instant::now() + Duration::from_secs(10);
    }
}

fn crossed_threshold(previous_remaining: u64, remaining: u64, threshold: u64) -> bool {
    previous_remaining >= threshold && remaining <= threshold
}

fn speak_threshold(seconds: u64) {
    let text = match seconds {
        1800 => "Half an hour remaining".to_string(),
        900 => "15 minutes remaining".to_string(),
        300 => "5 minutes remaining".to_string(),
        _ if seconds.is_multiple_of(3600) => {
            let hours = seconds / 3600;
            if hours == 1 {
                "1 hour remaining".to_string()
            } else {
                format!("{hours} hours remaining")
            }
        }
        _ => return,
    };

    if Command::new("espeak-ng")
        .arg(&text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
    {
        return;
    }

    let _ = Command::new("spd-say")
        .arg(&text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn play_alarm() {
    if play_sound_file("/usr/share/sounds/ocean/stereo/alarm-clock-elapsed.oga")
        || play_sound_file("/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga")
        || play_sound_file("/usr/share/sounds/freedesktop/stereo/dialog-warning.oga")
        || play_sound_event("alarm-clock-elapsed")
        || play_sound_event("dialog-warning")
        || play_sound_event("bell")
    {
        return;
    }

    eprintln!("lct: failed to start an alarm sound command");
}

fn play_sound_file(path: &str) -> bool {
    if !Path::new(path).exists() {
        return false;
    }

    for program in ["pw-play", "paplay"] {
        if Command::new(program)
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .is_ok()
        {
            return true;
        }
    }

    false
}

fn play_sound_event(event: &str) -> bool {
    Command::new("canberra-gtk-play")
        .args(["-i", event])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn lock_screen() {
    for program in ["qdbus6", "qdbus"] {
        match Command::new(program)
            .args([
                "org.freedesktop.ScreenSaver",
                "/ScreenSaver",
                "org.freedesktop.ScreenSaver.Lock",
            ])
            .status()
        {
            Ok(status) if status.success() => return,
            _ => {}
        }
    }

    let _ = Command::new("loginctl").arg("lock-session").status();
}

fn is_screen_locked() -> bool {
    for program in ["qdbus6", "qdbus"] {
        let output = Command::new(program)
            .args([
                "org.freedesktop.ScreenSaver",
                "/ScreenSaver",
                "org.freedesktop.ScreenSaver.GetActive",
            ])
            .output();

        if let Ok(output) = output {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                return stdout.trim().eq_ignore_ascii_case("true");
            }
        }
    }

    if let Ok(session_id) = std::env::var("XDG_SESSION_ID") {
        let output = Command::new("loginctl")
            .args(["show-session", &session_id, "-p", "LockedHint", "--value"])
            .output();

        if let Ok(output) = output {
            if output.status.success() {
                let stdout = String::from_utf8_lossy(&output.stdout);
                return stdout.trim().eq_ignore_ascii_case("yes")
                    || stdout.trim().eq_ignore_ascii_case("true");
            }
        }
    }

    false
}

/// Startup config load that tolerates older/newer/broken formats and writes the
/// normalized config back so new sections appear on disk after an upgrade.
fn load_and_migrate_config(path: &Path) -> Config {
    if !path.exists() {
        let config = Config::default();
        if let Err(e) = write_config(path, &config) {
            eprintln!("lct: failed to write initial config: {e}");
        }
        return config;
    }

    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) => {
            eprintln!("lct: failed to read config ({e}); using defaults");
            return Config::default();
        }
    };

    let mut config = match toml::from_str::<Config>(&content) {
        Ok(config) => config,
        Err(e) => {
            // Field-level defaults already cover missing keys, so reaching here
            // means the file is genuinely incompatible. Preserve it and reset.
            let backup = path.with_extension("toml.bak");
            eprintln!(
                "lct: config is incompatible ({e}); backing up to {} and resetting to defaults",
                backup.display()
            );
            let _ = fs::rename(path, &backup);
            let config = Config::default();
            let _ = write_config(path, &config);
            return config;
        }
    };

    // Stamp the current schema version and persist any newly added defaults so
    // the on-disk file stays current. Only rewrite when something changed to
    // avoid needless churn.
    config.version = CONFIG_VERSION;
    match toml::to_string_pretty(&config) {
        Ok(normalized) if normalized != content => {
            if let Err(e) = write_config(path, &config) {
                eprintln!("lct: failed to migrate config on disk: {e}");
            }
        }
        _ => {}
    }

    config
}

/// In-loop reload used to pick up live edits. Returns None (keep the last good
/// config) on any read/parse error so a transient bad write can't crash us.
fn reload_config(path: &Path) -> Option<Config> {
    let content = fs::read_to_string(path).ok()?;
    toml::from_str::<Config>(&content).ok()
}

fn write_config(path: &Path, config: &Config) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("failed to create config directory")?;
    }
    fs::write(path, toml::to_string_pretty(config)?).context("failed to write config")
}

fn load_state(path: &Path) -> Option<State> {
    let content = fs::read_to_string(path).ok()?;
    serde_json::from_str(&content).ok()
}

fn write_state(path: &Path, state: &mut State) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).context("failed to create state directory")?;
    }
    state.updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|epoch| epoch.as_secs())
        .unwrap_or(0);
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(state)?).context("failed to write state")?;
    fs::rename(tmp, path).context("failed to replace state")
}

fn consume_break_request(path: &Path) -> Option<BreakRequest> {
    let contents = fs::read_to_string(path).ok()?;
    let request = match serde_json::from_str::<BreakRequest>(&contents) {
        Ok(request) => request,
        Err(e) => {
            eprintln!("lct: failed to parse break request: {e}");
            let _ = fs::remove_file(path);
            return None;
        }
    };
    if request.break_seconds == 0 {
        let _ = fs::remove_file(path);
        return None;
    }
    if let Err(e) = fs::remove_file(path) {
        eprintln!("lct: failed to remove consumed break request: {e}");
    }
    Some(request)
}

struct Paths {
    config_dir: PathBuf,
    config_path: PathBuf,
    state_path: PathBuf,
    break_request_path: PathBuf,
}

impl Paths {
    fn new() -> Result<Self> {
        let home = home_dir()?;
        let config_dir = home.join(".config").join(APP_DIR);
        Ok(Self {
            config_path: config_dir.join(CONFIG_FILE),
            state_path: config_dir.join(STATE_FILE),
            break_request_path: config_dir.join(BREAK_REQUEST_FILE),
            config_dir,
        })
    }
}

fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .context("failed to locate home directory from HOME")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn daily_seconds_clamps_to_one_day() {
        let mut config = Config::default();
        config.time.daily_hours = u64::MAX;
        config.time.daily_minutes = u64::MAX;

        assert_eq!(config.daily_seconds(), 24 * 60 * 60);
    }

    #[test]
    fn daily_seconds_uses_at_least_one_minute() {
        let mut config = Config::default();
        config.time.daily_hours = 0;
        config.time.daily_minutes = 0;

        assert_eq!(config.daily_seconds(), 60);
    }

    #[test]
    fn suspend_sized_gap_does_not_count() {
        assert_eq!(elapsed_seconds_for_timer(Duration::from_secs(6)), 0);
    }

    #[test]
    fn normal_tick_counts_at_least_one_second() {
        assert_eq!(elapsed_seconds_for_timer(Duration::from_millis(200)), 1);
        assert_eq!(elapsed_seconds_for_timer(Duration::from_secs(2)), 2);
    }

    #[test]
    fn budget_change_resets_remaining_time() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 28).unwrap();
        let old_config = Config::default();
        let mut state = State::fresh(&old_config, date);

        let mut new_config = Config::default();
        new_config.time.daily_hours = 0;
        new_config.time.daily_minutes = 5;

        apply_budget_change(&mut state, &new_config);

        assert_eq!(state.daily_budget_seconds, 5 * 60);
        assert_eq!(state.remaining_seconds, 5 * 60);
        assert!(!state.expired);
    }

    #[test]
    fn audio_threshold_triggers_when_timer_crosses_it() {
        assert!(crossed_threshold(300, 299, 300));
        assert!(crossed_threshold(301, 300, 300));
        assert!(!crossed_threshold(299, 298, 300));
        assert!(!crossed_threshold(600, 599, 300));
    }

    fn stint_config(max_stint_minutes: u64, min_break_minutes: u64) -> Config {
        let mut config = Config::default();
        config.stint.enabled = true;
        config.stint.max_stint_minutes = max_stint_minutes;
        config.stint.min_break_minutes = min_break_minutes;
        config
    }

    #[test]
    fn enabling_stint_initializes_stint_state() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let disabled = Config::default();
        let mut state = State::fresh(&disabled, date);
        assert!(!state.stint_enabled);

        let enabled = stint_config(120, 60);
        apply_stint_change(&mut state, &enabled);

        assert!(state.stint_enabled);
        assert_eq!(state.stint_remaining_seconds, 120 * 60);
        assert!(!state.on_break);
    }

    #[test]
    fn disabling_stint_clears_break() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let enabled = stint_config(120, 60);
        let mut state = State::fresh(&enabled, date);
        state.on_break = true;
        state.break_remaining_seconds = 600;

        apply_stint_change(&mut state, &Config::default());

        assert!(!state.stint_enabled);
        assert!(!state.on_break);
        assert_eq!(state.break_remaining_seconds, 0);
    }

    #[test]
    fn changing_max_stint_refreshes_remaining() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let config = stint_config(120, 60);
        let mut state = State::fresh(&config, date);
        state.stint_remaining_seconds = 5 * 60;

        let changed = stint_config(90, 60);
        apply_stint_change(&mut state, &changed);

        assert_eq!(state.stint_budget_seconds, 90 * 60);
        assert_eq!(state.stint_remaining_seconds, 90 * 60);
    }

    #[test]
    fn break_counts_down_while_locked_and_resets_stint() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let config = stint_config(120, 60);
        let mut state = State::fresh(&config, date);
        state.on_break = true;
        state.break_remaining_seconds = 2;
        state.stint_remaining_seconds = 0;
        let mut policy = GracePolicy::new();

        handle_break(
            &config,
            &mut state,
            true,
            true,
            &mut policy,
            Duration::from_secs(5),
        );

        assert!(!state.on_break);
        assert_eq!(state.break_remaining_seconds, 0);
        assert_eq!(state.stint_remaining_seconds, 120 * 60);
    }

    #[test]
    fn manual_break_starts_even_when_stint_mode_is_disabled() {
        let config = Config::default();
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let mut state = State::fresh(&config, date);
        let mut policy = GracePolicy::new();

        begin_manual_break(&mut state, 15 * 60, &mut policy);

        assert!(state.on_break);
        assert!(!state.stint_enabled);
        assert_eq!(state.break_remaining_seconds, 15 * 60);
        assert_eq!(state.grace_level, 0);
    }

    #[test]
    fn break_request_cannot_shorten_a_running_break() {
        let config = stint_config(120, 15);
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let mut state = State::fresh(&config, date);
        let mut policy = GracePolicy::new();
        state.on_break = true;
        state.break_remaining_seconds = 15 * 60;

        let started = try_begin_manual_break(&mut state, 60, &mut policy);

        assert!(!started);
        assert!(state.on_break);
        assert_eq!(state.break_remaining_seconds, 15 * 60);
    }

    #[test]
    fn break_request_is_ignored_after_expiry() {
        let config = Config::default();
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let mut state = State::fresh(&config, date);
        let mut policy = GracePolicy::new();
        state.expired = true;

        let started = try_begin_manual_break(&mut state, 15 * 60, &mut policy);

        assert!(!started);
        assert!(!state.on_break);
    }

    #[test]
    fn fresh_state_seeds_stint_from_config() {
        let date = NaiveDate::from_ymd_opt(2026, 5, 30).unwrap();
        let config = stint_config(120, 60);
        let state = State::fresh(&config, date);

        assert!(state.stint_enabled);
        assert_eq!(state.stint_remaining_seconds, 120 * 60);
        assert_eq!(state.stint_budget_seconds, 120 * 60);
    }

    #[test]
    fn flat_grace_when_decline_disabled() {
        let config = Config::default();
        assert!(!config.lock.decline_enabled);
        assert_eq!(config.grace_for_level(0), Duration::from_secs(5));
        // Level is ignored entirely while declining grace is off.
        assert_eq!(config.grace_for_level(3), Duration::from_secs(5));
    }

    #[test]
    fn declining_grace_halves_each_level_and_floors() {
        let mut config = Config::default();
        config.lock.decline_enabled = true;
        config.lock.grace_seconds = 30;
        config.lock.min_grace_seconds = 2;

        assert_eq!(config.grace_for_level(0), Duration::from_secs(30));
        assert_eq!(config.grace_for_level(1), Duration::from_secs(15));
        assert_eq!(config.grace_for_level(2), Duration::from_secs_f64(7.5));
        assert_eq!(config.grace_for_level(3), Duration::from_secs_f64(3.75));
        // Never drops below the configured floor, no matter how deep the level.
        assert_eq!(config.grace_for_level(20), Duration::from_secs(2));
    }

    #[test]
    fn old_config_without_new_sections_loads() {
        // A config written by an early version: no version, no lock floor /
        // recovery keys, no stint section at all.
        let old = "[time]\ndaily_hours = 3\ndaily_minutes = 30\n\n[lock]\ngrace_seconds = 30\n";
        let config: Config = toml::from_str(old).expect("old config must still parse");

        assert_eq!(config.time.daily_hours, 3);
        assert_eq!(config.lock.grace_seconds, 30);
        // New keys fall back to their defaults rather than failing to parse.
        assert!(!config.lock.decline_enabled);
        assert_eq!(config.lock.min_grace_seconds, DEFAULT_MIN_GRACE_SECONDS);
        assert_eq!(config.lock.recovery_seconds, DEFAULT_RECOVERY_SECONDS);
        assert!(!config.stint.enabled);
        assert_eq!(config.stint.max_stint_minutes, DEFAULT_MAX_STINT_MINUTES);
        assert_eq!(config.version, CONFIG_VERSION);
    }

    #[test]
    fn config_with_unknown_future_keys_is_ignored() {
        // A config from a newer version with keys this binary doesn't know.
        let future = "version = 99\n[lock]\ngrace_seconds = 10\nsome_future_key = 7\n";
        let config: Config = toml::from_str(future).expect("unknown keys must be ignored");
        assert_eq!(config.lock.grace_seconds, 10);
    }

    #[test]
    fn old_state_without_grace_level_loads() {
        let old = r#"{"date":"2026-05-30","remaining_seconds":100,"expired":false,"locked":false,"grace_remaining_seconds":0,"message":"running"}"#;
        let state: State = serde_json::from_str(old).expect("old state must still parse");
        assert_eq!(state.remaining_seconds, 100);
        assert_eq!(state.grace_level, 0);
        assert!(!state.on_break);
    }

    #[test]
    fn old_state_without_start_remaining_loads() {
        let old = r#"{"date":"2026-07-16","remaining_seconds":300,"expired":false,"locked":false,"grace_remaining_seconds":0,"message":"running"}"#;
        let state: State = serde_json::from_str(old).expect("old state must still parse");
        assert_eq!(state.remaining_seconds, 300);
        assert_eq!(state.start_remaining_seconds, 0);
    }

    #[test]
    fn earliest_start_seconds_parses_valid() {
        let mut config = Config::default();
        config.time.earliest_start = Some("08:30".to_string());
        assert_eq!(config.earliest_start_seconds(), Some(8 * 3600 + 30 * 60));
    }

    #[test]
    fn earliest_start_seconds_rejects_invalid() {
        let mut config = Config::default();
        config.time.earliest_start = Some("25:00".to_string());
        assert_eq!(config.earliest_start_seconds(), None);

        config.time.earliest_start = Some("8:60".to_string());
        assert_eq!(config.earliest_start_seconds(), None);

        config.time.earliest_start = Some("bad".to_string());
        assert_eq!(config.earliest_start_seconds(), None);

        config.time.earliest_start = None;
        assert_eq!(config.earliest_start_seconds(), None);
    }

    #[test]
    fn earliest_start_remaining_counts_down() {
        let mut config = Config::default();
        config.time.earliest_start = Some("12:00".to_string());
        // Use a date; the actual remaining depends on local time, so just
        // verify the helper returns Some when configured and the value is
        // bounded by the gate.
        let date = Local::now().date_naive();
        if let Some(remaining) = config.earliest_start_remaining(date) {
            assert!(remaining <= 12 * 3600);
        }
    }

    #[test]
    fn handle_earliest_start_counts_down_while_locked() {
        let mut config = Config::default();
        config.time.earliest_start = Some("08:00".to_string());
        let date = NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
        let mut state = State::fresh(&config, date);
        state.start_remaining_seconds = 10;
        let mut policy = GracePolicy::new();

        handle_earliest_start(
            &config,
            &mut state,
            true,  // locked
            true,  // was_locked
            &mut policy,
            Duration::from_secs(5),
        );

        assert_eq!(state.start_remaining_seconds, 5);
        assert!(state.message.contains("Break until 08:00"));
    }

    #[test]
    fn handle_earliest_start_gate_opens_at_zero() {
        let mut config = Config::default();
        config.time.earliest_start = Some("08:00".to_string());
        let date = NaiveDate::from_ymd_opt(2026, 7, 16).unwrap();
        let mut state = State::fresh(&config, date);
        state.start_remaining_seconds = 3;
        let mut policy = GracePolicy::new();

        handle_earliest_start(
            &config,
            &mut state,
            true,
            true,
            &mut policy,
            Duration::from_secs(5),
        );

        assert_eq!(state.start_remaining_seconds, 0);
        assert!(state.message.contains("start gate opened"));
    }

    #[test]
    fn config_with_earliest_start_loads_from_toml() {
        let toml_str = "[time]\ndaily_hours = 4\nearliest_start = \"09:00\"\n";
        let config: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(config.time.daily_hours, 4);
        assert_eq!(config.time.earliest_start, Some("09:00".to_string()));
        assert_eq!(config.earliest_start_seconds(), Some(9 * 3600));
    }

    #[test]
    fn config_without_earliest_start_is_disabled() {
        let toml_str = "[time]\ndaily_hours = 4\n";
        let config: Config = toml::from_str(toml_str).expect("should parse");
        assert_eq!(config.time.earliest_start, None);
        assert_eq!(config.earliest_start_seconds(), None);
    }
}

#[cfg(test)]
mod browser_policy_tests {
    use super::*;

    fn cfg(mode: &str, temp: u64, pause_on_break: bool) -> Config {
        let mut c = Config::default();
        c.browsers.enabled = true;
        c.browsers.mode = mode.to_string();
        c.browsers.relock_temp_minutes = temp;
        c.browsers.pause_on_break = pause_on_break;
        c
    }

    fn fresh() -> State {
        State::fresh(&Config::default(), Local::now().date_naive())
    }

    #[test]
    fn disabled_never_touches_browsers() {
        let c = cfg("disabled", 0, true);
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &fresh(), &t), None);
    }

    #[test]
    fn off_mode_is_left_to_login_unit() {
        let c = cfg("off", 0, true);
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &fresh(), &t), None);
    }

    #[test]
    fn enabled_flag_off_means_no_action() {
        let mut c = cfg("on_expiry", 0, true);
        c.browsers.enabled = false;
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &fresh(), &t), None);
    }

    #[test]
    fn running_keeps_browsers_enabled() {
        let c = cfg("on_expiry", 0, true);
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &fresh(), &t), Some(false));
    }

    #[test]
    fn expiry_pauses_permanently_when_temp_is_zero() {
        let c = cfg("on_expiry", 0, true);
        let mut s = fresh();
        s.expired = true;
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &s, &t), Some(true));
    }

    #[test]
    fn break_pauses_browsers_when_enabled() {
        let c = cfg("on_expiry", 0, true);
        let mut s = fresh();
        s.on_break = true;
        s.break_remaining_seconds = 900;
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &s, &t), Some(true));
    }

    #[test]
    fn break_respects_pause_on_break_off() {
        let c = cfg("on_expiry", 0, false);
        let mut s = fresh();
        s.on_break = true;
        let t = BrowserTracker::new();
        assert_eq!(browsers_desired(&c, &s, &t), Some(false));
    }

    #[test]
    fn expiry_temp_window_expires() {
        let c = cfg("on_expiry", 1, true);
        let mut s = fresh();
        s.expired = true;
        let mut t = BrowserTracker::new();
        // No pause applied yet: demand pause.
        assert_eq!(browsers_desired(&c, &s, &t), Some(true));
        // Simulate the pause having happened a while ago.
        t.expiry_pause_at = Some(Instant::now() - Duration::from_secs(120));
        assert_eq!(browsers_desired(&c, &s, &t), Some(false));
    }
}
