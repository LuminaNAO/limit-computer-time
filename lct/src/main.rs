use std::fs::File;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Local;

use browser_gate::Gate;
use lct_common::config::{Config, MAX_DAILY_MINUTES};
use lct_common::desktop::{is_screen_locked, lock_screen, play_alarm};
use lct_common::password;
use lct_common::paths::Paths;
use lct_common::request::{self, Request, RequestKind, RequestOutcome};
use lct_common::state::{format_hms, unix_now, State};

/// Start a manual break, or Err with the reason it was refused.
fn try_begin_manual_break(
    state: &mut State,
    break_seconds: u64,
    policy: &mut GracePolicy,
) -> Result<(), &'static str> {
    if state.expired {
        return Err("Today's time has already run out, so there is no break to start.");
    }
    // A request while a break is running would overwrite the countdown, letting a
    // short manual break replace a mandatory stint break and re-arm a full stint.
    if state.on_break {
        return Err("A break is already running.");
    }
    begin_manual_break(state, break_seconds, policy);
    Ok(())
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

/// What the main loop must do after a request was applied.
#[derive(Debug, Default, PartialEq, Eq)]
struct Effects {
    /// Lock the screen now (a break started).
    lock: bool,
    /// Today's remaining time changed: re-arm the spoken cues and the alarm.
    timer_changed: bool,
    /// Away time counted toward a voluntary break starts again from zero.
    reset_away: bool,
}

/// Apply one request to the state. `password_ok` is the daemon's own check of
/// the password carried in the request; loosening requests are refused
/// without it. `today` and `now` (unix seconds) are passed in so tests can
/// fake the clock.
fn apply_request(
    state: &mut State,
    config: &Config,
    request: &Request,
    password_ok: bool,
    today: chrono::NaiveDate,
    now: u64,
    policy: &mut GracePolicy,
) -> (RequestOutcome, Effects) {
    let mut effects = Effects::default();
    let result = if let Err(reason) = request.check_fresh(today, now) {
        Err(reason)
    } else if request.action.loosens() && !password_ok {
        Err("Wrong or missing password; nothing changed.".to_string())
    } else {
        match request.action {
            RequestKind::Break { minutes } => {
                let seconds = minutes.clamp(1, MAX_DAILY_MINUTES) * 60;
                try_begin_manual_break(state, seconds, policy)
                    .map(|()| {
                        effects.lock = true;
                        effects.reset_away = true;
                        format!("Break started: {}.", format_hms(seconds))
                    })
                    .map_err(str::to_string)
            }
            RequestKind::CancelBreak => cancel_break(state, config, policy).map(|()| {
                effects.reset_away = true;
                "Break cancelled; a fresh stint has started.".to_string()
            }),
            RequestKind::AddMinutes { minutes } => {
                add_extra_time(state, minutes, policy).map(|()| {
                    effects.timer_changed = true;
                    format!(
                        "Added {minutes} min for today; {} left today.",
                        format_hms(state.remaining_seconds)
                    )
                })
            }
            RequestKind::ResetToday => {
                reset_today(state, policy);
                effects.timer_changed = true;
                Ok(format!(
                    "Today's usage reset; {} left today.",
                    format_hms(state.remaining_seconds)
                ))
            }
        }
    };

    let (applied, message) = match result {
        Ok(message) => (true, message),
        Err(message) => (false, message),
    };
    eprintln!(
        "lct: request {:?} {}: {message}",
        request.action,
        if applied { "applied" } else { "refused" }
    );
    let outcome = RequestOutcome {
        id: request.id.clone(),
        applied,
        message,
    };
    (outcome, effects)
}

/// End a running break (manual or maximum-stint) and start a fresh stint, so
/// the next stint break is a full stint away.
fn cancel_break(state: &mut State, config: &Config, policy: &mut GracePolicy) -> Result<(), String> {
    if !state.on_break {
        return Err(if state.start_remaining_seconds > 0 {
            "No break is running (the earliest start time is a separate setting under Limits)."
        } else {
            "No break is running."
        }
        .to_string());
    }
    state.on_break = false;
    state.break_remaining_seconds = 0;
    state.stint_remaining_seconds = config.max_stint_seconds();
    state.grace_level = 0;
    state.grace_remaining_seconds = 0;
    state.message = "break cancelled: stint reset".to_string();
    policy.reset();
    Ok(())
}

/// Add time to today only. If the day had expired, enforcement ends until
/// the new time runs out. The configured daily budget is not touched.
fn add_extra_time(state: &mut State, minutes: u64, policy: &mut GracePolicy) -> Result<(), String> {
    if !(1..=MAX_DAILY_MINUTES).contains(&minutes) {
        return Err(format!("Minutes must be between 1 and {MAX_DAILY_MINUTES}."));
    }
    let seconds = minutes * 60;
    let max_extra = MAX_DAILY_MINUTES * 60;
    if state.extra_seconds.saturating_add(seconds) > max_extra {
        return Err(format!(
            "Extra time today is capped at {}; {} already added.",
            format_hms(max_extra),
            format_hms(state.extra_seconds)
        ));
    }
    state.extra_seconds += seconds;
    state.remaining_seconds = state.remaining_seconds.saturating_add(seconds);
    if state.expired {
        state.expired = false;
        state.grace_level = 0;
        state.grace_remaining_seconds = 0;
        policy.reset();
    }
    state.message = "extra time added".to_string();
    Ok(())
}

/// Today's used time back to zero: the full daily budget is available again,
/// extra time is dropped and the expired and declining-grace state is
/// cleared. A running break and the stint counter are left alone (Cancel
/// break ends a break).
fn reset_today(state: &mut State, policy: &mut GracePolicy) {
    state.extra_seconds = 0;
    state.remaining_seconds = state.daily_budget_seconds;
    state.expired = false;
    state.grace_level = 0;
    state.grace_remaining_seconds = 0;
    state.message = "today's usage reset".to_string();
    policy.reset();
}

/// Start a new day when the date changed: full budget, no extra time, full
/// stint. Recent request outcomes are kept for clients still waiting on them.
/// Returns true when the day rolled over.
fn roll_day(state: &mut State, config: &Config, today: chrono::NaiveDate) -> bool {
    if state.date == today {
        return false;
    }
    let done = std::mem::take(&mut state.requests_done);
    *state = State::fresh(config, today);
    state.requests_done = done;
    true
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

/// Spoken thresholds already announced today, and when the next alarm may ring.
struct CueState {
    fired: Vec<u64>,
    next_alarm: Instant,
}

impl CueState {
    fn new() -> Self {
        Self {
            fired: Vec::new(),
            next_alarm: Instant::now(),
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

fn main() -> Result<()> {
    let paths = Paths::new()?;
    std::fs::create_dir_all(&paths.config_dir).context("failed to create config directory")?;

    let _lock = acquire_instance_lock(&paths.instance_lock)?;

    let mut config = Config::load_and_migrate(&paths.config);
    let today = Local::now().date_naive();
    let mut state = State::load(&paths.state)
        .filter(|state| state.date == today)
        .unwrap_or_else(|| State::fresh(&config, today));
    apply_budget_change(&mut state, &config);
    state.save(&paths.state)?;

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
        if let Some(reloaded) = Config::try_load(&paths.config) {
            config = reloaded;
        }
        let now_date = Local::now().date_naive();
        if roll_day(&mut state, &config, now_date) {
            cue_state.reset();
            grace_policy.reset();
            away_streak_seconds = 0;
        }
        if apply_budget_change(&mut state, &config) {
            cue_state.reset();
        }
        apply_stint_change(&mut state, &config);
        apply_earliest_start_change(&mut state, &config);

        let now = Instant::now();
        let elapsed = now.saturating_duration_since(last_tick);
        last_tick = now;

        for request in request::drain(&paths.requests) {
            let password_ok = password::matches(&paths.password, request.password.as_deref());
            let (outcome, effects) = apply_request(
                &mut state,
                &config,
                &request,
                password_ok,
                now_date,
                unix_now(),
                &mut grace_policy,
            );
            state.record(outcome);
            if effects.reset_away {
                away_streak_seconds = 0;
            }
            if effects.timer_changed {
                cue_state.reset();
            }
            if effects.lock {
                lock_screen();
            }
        }

        let locked = is_screen_locked();

        // Earliest-start gate: before the configured time, treat as break.
        if state.start_remaining_seconds > 0 {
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
        state.save(&paths.state)?;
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
    let bin = lct_common::desktop::find_binary("browser-gate");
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
        _ => match gate.resume(names) {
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

/// Follow a budget edit while keeping the time already used today, so
/// changing 5h to 4h after 3h of use leaves 1h, not 4h. Extra time added for
/// today stays on top of the new budget. Returns true when the budget changed.
fn apply_budget_change(state: &mut State, config: &Config) -> bool {
    let budget_seconds = config.daily_seconds();
    if state.daily_budget_seconds == budget_seconds {
        return false;
    }

    let used = state.used_seconds();
    state.daily_budget_seconds = budget_seconds;
    state.remaining_seconds = budget_seconds
        .saturating_add(state.extra_seconds)
        .saturating_sub(used);
    // At zero the main loop expires and locks on the next unlocked tick.
    if state.remaining_seconds > 0 {
        state.expired = false;
        state.grace_remaining_seconds = 0;
    }
    state.message = "budget updated".to_string();
    true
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

/// Recompute the earliest-start countdown from the clock every tick. Zero once
/// the gate has opened or is unset, so a skipped second or a removed setting
/// cannot leave a stale countdown behind.
fn apply_earliest_start_change(state: &mut State, config: &Config) {
    state.start_remaining_seconds = config.earliest_start_remaining(state.date).unwrap_or(0);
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
        }
    }

    // The alarm follows the clock, so adding time after it started stops it.
    let alarm_due = state.remaining_seconds > 0 && state.remaining_seconds <= 5 * 60;
    if alarm_due && Instant::now() >= cue_state.next_alarm {
        if !play_alarm() {
            eprintln!("lct: failed to start an alarm sound command");
        }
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

    lct_common::desktop::speak(&text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;
    use lct_common::config::{
        CONFIG_VERSION, DEFAULT_MAX_STINT_MINUTES, DEFAULT_MIN_GRACE_SECONDS,
        DEFAULT_RECOVERY_SECONDS,
    };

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
    fn budget_change_keeps_time_already_used() {
        // B3: 5h budget, 3h used, lowered to 4h -> 1h left, not 4h.
        let date = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let mut state = State::fresh(&Config::default(), date);
        state.remaining_seconds = 2 * 3600;

        let mut lower = Config::default();
        lower.time.daily_hours = 4;
        assert!(apply_budget_change(&mut state, &lower));
        assert_eq!(state.remaining_seconds, 3600);
        assert!(!apply_budget_change(&mut state, &lower));

        // Lowered below the time used: nothing left.
        let mut tiny = Config::default();
        tiny.time.daily_hours = 1;
        apply_budget_change(&mut state, &tiny);
        assert_eq!(state.remaining_seconds, 0);
    }

    #[test]
    fn budget_raise_after_expiry_clears_expired() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let mut state = State::fresh(&Config::default(), date);
        state.remaining_seconds = 0;
        state.expired = true;

        let mut more = Config::default();
        more.time.daily_hours = 6;
        apply_budget_change(&mut state, &more);
        assert_eq!(state.remaining_seconds, 3600);
        assert!(!state.expired);
    }

    #[test]
    fn earliest_start_countdown_clears_when_unset() {
        // B5: a stale countdown must not survive the setting being removed.
        let date = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();
        let mut state = State::fresh(&Config::default(), date);
        state.start_remaining_seconds = 500;
        apply_earliest_start_change(&mut state, &Config::default());
        assert_eq!(state.start_remaining_seconds, 0);
    }

    #[test]
    fn earliest_start_countdown_clears_once_passed() {
        let mut config = Config::default();
        config.time.earliest_start = Some("00:00".to_string());
        let yesterday = Local::now().date_naive().pred_opt().unwrap();
        let mut state = State::fresh(&Config::default(), yesterday);
        state.start_remaining_seconds = 500;
        apply_earliest_start_change(&mut state, &config);
        assert_eq!(state.start_remaining_seconds, 0);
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

        assert!(started.is_err());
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

        assert!(started.is_err());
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
        let config = Config::from_toml(old).expect("old config must still parse");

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
        let config = Config::from_toml(future).expect("unknown keys must be ignored");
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
        let config = Config::from_toml(toml_str).expect("should parse");
        assert_eq!(config.time.daily_hours, 4);
        assert_eq!(config.time.earliest_start, Some("09:00".to_string()));
        assert_eq!(config.earliest_start_seconds(), Some(9 * 3600));
    }

    #[test]
    fn config_without_earliest_start_is_disabled() {
        let toml_str = "[time]\ndaily_hours = 4\n";
        let config = Config::from_toml(toml_str).expect("should parse");
        assert_eq!(config.time.earliest_start, None);
        assert_eq!(config.earliest_start_seconds(), None);
    }
}

#[cfg(test)]
mod request_tests {
    //! The daemon side of each request, on a fake clock: `today` and `now`
    //! are passed in, nothing reads the real time or touches the session.
    use super::*;
    use chrono::NaiveDate;
    use lct_common::testutil::TempDir;

    const NOW: u64 = 1_800_000_000;

    fn day() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 5).unwrap()
    }

    fn stint_config() -> Config {
        let mut config = Config::default();
        config.stint.enabled = true;
        config.stint.max_stint_minutes = 120;
        config.stint.min_break_minutes = 60;
        config
    }

    fn req(action: RequestKind) -> Request {
        Request::new(action, day(), NOW)
    }

    fn apply(state: &mut State, config: &Config, action: RequestKind) -> (RequestOutcome, Effects) {
        apply_request(state, config, &req(action), true, day(), NOW, &mut GracePolicy::new())
    }

    #[test]
    fn cancel_manual_break() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        let mut policy = GracePolicy::new();
        try_begin_manual_break(&mut state, 15 * 60, &mut policy).unwrap();
        let remaining = state.remaining_seconds;

        let (outcome, effects) = apply(&mut state, &config, RequestKind::CancelBreak);
        assert!(outcome.applied, "{}", outcome.message);
        assert!(!state.on_break);
        assert_eq!(state.break_remaining_seconds, 0);
        assert_eq!(state.remaining_seconds, remaining, "daily time untouched");
        assert!(!effects.lock);
    }

    #[test]
    fn cancel_stint_break_starts_a_fresh_stint() {
        let config = stint_config();
        let mut state = State::fresh(&config, day());
        // Forced break after a full stint.
        state.stint_remaining_seconds = 0;
        state.on_break = true;
        state.break_remaining_seconds = config.min_break_seconds();
        state.grace_level = 2;

        let (outcome, _) = apply(&mut state, &config, RequestKind::CancelBreak);
        assert!(outcome.applied);
        assert!(!state.on_break);
        assert_eq!(state.stint_remaining_seconds, 120 * 60);
        assert_eq!(state.grace_level, 0);

        // A full stint is ahead, so the next running tick does not break again.
        assert!(state.stint_remaining_seconds > 1);
    }

    #[test]
    fn cancel_with_no_break_says_so() {
        let config = stint_config();
        let mut state = State::fresh(&config, day());
        state.stint_remaining_seconds = 300;
        let before = serde_json::to_value(&state).unwrap();

        let (outcome, effects) = apply(&mut state, &config, RequestKind::CancelBreak);
        assert!(!outcome.applied);
        assert_eq!(outcome.message, "No break is running.");
        assert_eq!(effects, Effects::default());
        assert_eq!(serde_json::to_value(&state).unwrap(), before, "nothing changed");
    }

    #[test]
    fn add_minutes_before_expiry() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        state.remaining_seconds = 600;

        let (outcome, effects) = apply(&mut state, &config, RequestKind::AddMinutes { minutes: 30 });
        assert!(outcome.applied);
        assert!(effects.timer_changed);
        assert_eq!(state.remaining_seconds, 600 + 1800);
        assert_eq!(state.extra_seconds, 1800);
        assert_eq!(state.daily_budget_seconds, config.daily_seconds(), "limit untouched");
        assert!(!state.expired);
    }

    #[test]
    fn add_minutes_after_expiry_ends_enforcement() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        state.remaining_seconds = 0;
        state.expired = true;
        state.grace_level = 3;
        state.grace_remaining_seconds = 4;
        let mut policy = GracePolicy::new();
        policy.pending_escalate = true;

        let (outcome, _) = apply_request(
            &mut state,
            &config,
            &req(RequestKind::AddMinutes { minutes: 30 }),
            true,
            day(),
            NOW,
            &mut policy,
        );
        assert!(outcome.applied);
        assert!(!state.expired);
        assert_eq!(state.remaining_seconds, 1800);
        assert_eq!(state.grace_level, 0);
        assert_eq!(state.grace_remaining_seconds, 0);
        assert!(!policy.pending_escalate);
        assert_eq!(state.used_seconds(), config.daily_seconds());
    }

    #[test]
    fn add_minutes_rejects_zero_and_caps_extra() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        assert!(!apply(&mut state, &config, RequestKind::AddMinutes { minutes: 0 }).0.applied);
        assert!(apply(&mut state, &config, RequestKind::AddMinutes { minutes: MAX_DAILY_MINUTES }).0.applied);
        let (outcome, _) = apply(&mut state, &config, RequestKind::AddMinutes { minutes: 1 });
        assert!(!outcome.applied);
        assert_eq!(state.extra_seconds, MAX_DAILY_MINUTES * 60);
    }

    #[test]
    fn extra_time_survives_a_budget_edit_and_counts_as_used() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        state.remaining_seconds = 3600; // 4h used of 5h
        apply(&mut state, &config, RequestKind::AddMinutes { minutes: 30 });
        assert_eq!(state.remaining_seconds, 5400);

        let mut six = Config::default();
        six.time.daily_hours = 6;
        apply_budget_change(&mut state, &six);
        // 6h + 30m extra - 4h used.
        assert_eq!(state.remaining_seconds, 2 * 3600 + 1800);
        assert_eq!(state.extra_seconds, 1800);
    }

    #[test]
    fn add_minutes_then_midnight_reset() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        state.remaining_seconds = 0;
        state.expired = true;
        let (outcome, _) = apply(&mut state, &config, RequestKind::AddMinutes { minutes: 30 });
        state.record(outcome);
        assert_eq!(state.remaining_seconds, 1800);

        // Same day: nothing rolls.
        assert!(!roll_day(&mut state, &config, day()));
        assert_eq!(state.extra_seconds, 1800);

        // Midnight: back to the plain budget, extra gone, outcome kept.
        let tomorrow = day().succ_opt().unwrap();
        assert!(roll_day(&mut state, &config, tomorrow));
        assert_eq!(state.date, tomorrow);
        assert_eq!(state.extra_seconds, 0);
        assert_eq!(state.remaining_seconds, config.daily_seconds());
        assert_eq!(state.daily_budget_seconds, config.daily_seconds());
        assert!(!state.expired);
        assert_eq!(state.requests_done.len(), 1);
    }

    #[test]
    fn yesterdays_request_is_ignored_after_midnight() {
        let config = Config::default();
        let mut state = State::fresh(&config, day().succ_opt().unwrap());
        let late = req(RequestKind::AddMinutes { minutes: 30 });
        let (outcome, effects) = apply_request(
            &mut state,
            &config,
            &late,
            true,
            day().succ_opt().unwrap(),
            NOW + 5,
            &mut GracePolicy::new(),
        );
        assert!(!outcome.applied);
        assert!(outcome.message.contains("day has changed"), "{}", outcome.message);
        assert_eq!(effects, Effects::default());
        assert_eq!(state.extra_seconds, 0);
    }

    #[test]
    fn old_request_is_ignored() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        let (outcome, _) = apply_request(
            &mut state,
            &config,
            &req(RequestKind::ResetToday),
            true,
            day(),
            NOW + request::REQUEST_TTL_SECONDS + 1,
            &mut GracePolicy::new(),
        );
        assert!(!outcome.applied);
    }

    #[test]
    fn reset_today_restores_the_full_budget() {
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        apply(&mut state, &config, RequestKind::AddMinutes { minutes: 30 });
        state.remaining_seconds = 0;
        state.expired = true;
        state.grace_level = 2;
        state.grace_remaining_seconds = 3;

        let (outcome, effects) = apply(&mut state, &config, RequestKind::ResetToday);
        assert!(outcome.applied);
        assert!(effects.timer_changed);
        assert_eq!(state.remaining_seconds, config.daily_seconds());
        assert_eq!(state.used_seconds(), 0);
        assert_eq!(state.extra_seconds, 0);
        assert!(!state.expired);
        assert_eq!(state.grace_level, 0);
        assert_eq!(state.grace_remaining_seconds, 0);
        assert_eq!(state.daily_budget_seconds, config.daily_seconds(), "limit untouched");
    }

    #[test]
    fn reset_today_leaves_a_running_break_alone() {
        let config = stint_config();
        let mut state = State::fresh(&config, day());
        state.on_break = true;
        state.break_remaining_seconds = 600;
        apply(&mut state, &config, RequestKind::ResetToday);
        assert!(state.on_break);
        assert_eq!(state.break_remaining_seconds, 600);
    }

    #[test]
    fn loosening_requests_need_the_password_break_does_not() {
        let config = stint_config();
        for action in [
            RequestKind::CancelBreak,
            RequestKind::AddMinutes { minutes: 30 },
            RequestKind::ResetToday,
        ] {
            let mut state = State::fresh(&config, day());
            state.on_break = true;
            state.break_remaining_seconds = 600;
            state.remaining_seconds = 0;
            state.expired = true;
            let before = serde_json::to_value(&state).unwrap();
            let (outcome, effects) = apply_request(
                &mut state,
                &config,
                &req(action),
                false,
                day(),
                NOW,
                &mut GracePolicy::new(),
            );
            assert!(!outcome.applied, "{action:?}");
            assert!(outcome.message.contains("password"), "{}", outcome.message);
            assert_eq!(effects, Effects::default());
            assert_eq!(serde_json::to_value(&state).unwrap(), before, "{action:?}");
        }

        let mut state = State::fresh(&config, day());
        let (outcome, effects) = apply_request(
            &mut state,
            &config,
            &req(RequestKind::Break { minutes: 10 }),
            false,
            day(),
            NOW,
            &mut GracePolicy::new(),
        );
        assert!(outcome.applied);
        assert!(effects.lock);
        assert_eq!(state.break_remaining_seconds, 600);
    }

    #[test]
    fn hand_written_request_needs_the_right_password() {
        // The daemon checks the password file itself: a request file written
        // by hand without the password is refused.
        let dir = TempDir::new("daemon-pw");
        let paths = Paths::under(dir.path());
        lct_common::password::write(&paths.password, "pw").unwrap();
        let config = Config::default();
        let mut state = State::fresh(&config, day());
        state.remaining_seconds = 0;
        state.expired = true;

        let mut forged = req(RequestKind::AddMinutes { minutes: 60 });
        forged.password = Some("guess".into());
        forged.submit(&paths.requests).unwrap();
        let mut good = req(RequestKind::AddMinutes { minutes: 5 });
        good.password = Some("pw".into());
        good.submit(&paths.requests).unwrap();

        for request in request::drain(&paths.requests) {
            let ok = password::matches(&paths.password, request.password.as_deref());
            let (outcome, _) = apply_request(
                &mut state,
                &config,
                &request,
                ok,
                day(),
                NOW,
                &mut GracePolicy::new(),
            );
            state.record(outcome);
        }
        assert_eq!(state.extra_seconds, 300);
        assert_eq!(state.requests_done.len(), 2);
        let refused = state.requests_done.iter().find(|o| o.id == forged.id).unwrap();
        assert!(!refused.applied);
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
