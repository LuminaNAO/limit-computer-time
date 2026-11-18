use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use dialoguer::{Confirm, FuzzySelect, Input, Select};
use serde::{Deserialize, Serialize};

const CONFIG_DIR: &str = "lct";
const CONFIG_FILE: &str = "config.toml";
const BREAK_REQUEST_FILE: &str = "break-request.json";
const SERVICE_NAME: &str = "lct.service";
const OVERLAY_DESKTOP_FILE: &str = "lct-overlay.desktop";
const OVERLAY_PID_FILE: &str = "overlay.pid";
const PLASMA_DESKTOP_SHELL_PACKAGE: &str = "org.kde.plasma.desktop";
const LEGACY_LCT_LOCKSCREEN_PACKAGE: &str = "org.lct.lockscreen.desktop";
const QML_XHR_ENV_FILE: &str = "lct.conf";
const MAX_DAILY_MINUTES: u64 = 24 * 60;
/// The daemon rewrites state.json every second; a file older than this means
/// the daemon is not running and the countdown shown in it is stale.
const STATE_STALE_SECONDS: u64 = 10;
/// Bump when the on-disk config layout changes in a way that needs migration.
const CONFIG_VERSION: u32 = 1;

// Field-level serde defaults keep configs written by older versions loading
// cleanly (missing keys fall back), while unknown keys from newer versions are
// ignored. Keep these in sync with the daemon's defaults.
fn default_config_version() -> u32 {
    CONFIG_VERSION
}
fn default_daily_hours() -> u64 {
    5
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
    5
}
fn default_min_grace_seconds() -> u64 {
    2
}
fn default_recovery_seconds() -> u64 {
    60
}
fn default_max_stint_minutes() -> u64 {
    120
}
fn default_min_break_minutes() -> u64 {
    60
}
fn default_browser_names() -> Vec<String> {
    vec!["firefox".to_string(), "chromium".to_string()]
}
fn default_browser_lock_min_minutes() -> u64 {
    5
}

#[derive(Debug, Serialize, Deserialize, Clone)]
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

#[derive(Debug, Serialize, Deserialize, Clone)]
struct TimeConfig {
    #[serde(default = "default_daily_hours")]
    daily_hours: u64,
    #[serde(default)]
    daily_minutes: u64,
    /// Optional earliest-start gate in "HH:MM" (local). Before this time the
    /// machine is treated as break-time.
    #[serde(default)]
    earliest_start: Option<String>,
}

impl Default for TimeConfig {
    fn default() -> Self {
        Self {
            daily_hours: 5,
            daily_minutes: 0,
            earliest_start: None,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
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

#[derive(Debug, Serialize, Deserialize, Clone)]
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

#[derive(Debug, Serialize, Deserialize, Clone)]
struct AudioConfig {
    #[serde(default = "default_true")]
    enabled: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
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
            grace_seconds: 5,
            decline_enabled: false,
            min_grace_seconds: 2,
            recovery_seconds: 60,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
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
            max_stint_minutes: 120,
            min_break_minutes: 60,
        }
    }
}

/// Browser pause/resume gate (browser-gate). `mode` decides what happens when
/// the daily timer expires and when the machine starts:
///   "off"             browsers always paused at login (parent sets the budget)
///   "on_expiry"       pause browsers when time runs out, resume on reset
///   "disabled"        gate never touches browsers automatically
#[derive(Debug, Serialize, Deserialize, Clone)]
struct BrowserConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default = "default_browser_mode")]
    mode: String,
    #[serde(default = "default_browser_names")]
    names: Vec<String>,
    /// Auto-resume the gate this many minutes after expiry. 0 = stay paused.
    #[serde(default)]
    relock_temp_minutes: u64,
    /// Pause browsers immediately when a break begins.
    #[serde(default = "default_true")]
    pause_on_break: bool,
    /// Minutes after the fix above for the TUI's quick "pause for N minutes".
    #[serde(default = "default_browser_lock_min_minutes")]
    quick_minutes: u64,
}

fn default_browser_mode() -> String {
    "off".to_string()
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            mode: "off".to_string(),
            names: vec!["firefox".to_string(), "chromium".to_string()],
            relock_temp_minutes: 0,
            pause_on_break: true,
            quick_minutes: 5,
        }
    }
}

#[derive(Debug, Deserialize)]
struct TimerState {
    remaining_seconds: u64,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    locked: bool,
    #[serde(default)]
    grace_remaining_seconds: u64,
    #[serde(default)]
    stint_enabled: bool,
    #[serde(default)]
    stint_remaining_seconds: u64,
    #[serde(default)]
    on_break: bool,
    #[serde(default)]
    break_remaining_seconds: u64,
    #[serde(default)]
    #[allow(dead_code)]
    start_remaining_seconds: u64,
}

#[derive(Debug, Serialize)]
struct BreakRequest {
    break_seconds: u64,
}

fn read_state() -> Option<TimerState> {
    let contents = fs::read_to_string(state_path()).ok()?;
    serde_json::from_str(&contents).ok()
}

fn state_is_stale() -> bool {
    match fs::metadata(state_path()).and_then(|meta| meta.modified()) {
        Ok(modified) => modified
            .elapsed()
            .map(|age| age.as_secs() > STATE_STALE_SECONDS)
            .unwrap_or(false),
        Err(_) => true,
    }
}

fn format_time(total_seconds: u64) -> String {
    let h = total_seconds / 3600;
    let m = (total_seconds % 3600) / 60;
    let s = total_seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn format_minutes(total_minutes: u64) -> String {
    let h = total_minutes / 60;
    let m = total_minutes % 60;
    if h > 0 && m > 0 {
        format!("{h}h {m}m")
    } else if h > 0 {
        format!("{h}h")
    } else {
        format!("{m}m")
    }
}

fn format_seconds(total_seconds: u64) -> String {
    if total_seconds >= 60 && total_seconds.is_multiple_of(60) {
        format_minutes(total_seconds / 60)
    } else if total_seconds >= 60 {
        format!("{}m {}s", total_seconds / 60, total_seconds % 60)
    } else {
        format!("{total_seconds}s")
    }
}

fn main() -> Result<()> {
    println!(
        "Limit Computer Time v{} - Configuration",
        env!("CARGO_PKG_VERSION")
    );
    println!("==================================\n");

    check_dependencies();

    let mut menu_position = 0usize;
    loop {
        let mut cfg = load_config();
        print_current_settings(&cfg);

        let options = vec![
            "Have a break now",
            "Set daily time budget",
            "Set earliest start time",
            "Set overlay position",
            "Enable/disable overlay",
            "Enable/disable audio cues",
            "Test time alert now",
            "Test alarm now",
            "Test lock now",
            "Install/update lock screen timer",
            "Remove lock screen timer",
            "Set expired unlock grace period",
            "Enable/disable declining grace",
            "Set declining grace limits",
            "Enable/disable maximum stint mode",
            "Set maximum stint and minimum break",
            "Enable/disable autostart service",
            "Start service now",
            "Stop service now",
            "Pause browsers now",
            "Pause browsers for N minutes",
            "Enable browsers now",
            "Enable/disable browser lock",
            "Set browser lock behaviour",
            "Set browser list",
            "Exit",
        ];

        let selection = FuzzySelect::new()
            .with_prompt("Choose an option")
            .items(&options)
            .default(menu_position.min(options.len().saturating_sub(1)))
            .vim_mode(true)
            .interact()?;
        menu_position = selection;

        match selection {
            0 => have_break_now()?,
            1 => set_daily_budget(&mut cfg)?,
            2 => set_earliest_start(&mut cfg)?,
            3 => set_overlay_position(&mut cfg)?,
            4 => toggle_overlay(&mut cfg)?,
            5 => toggle_audio(&mut cfg)?,
            6 => test_time_alert()?,
            7 => test_alarm()?,
            8 => test_lock()?,
            9 => install_lock_screen_timer()?,
            10 => remove_lock_screen_timer()?,
            11 => set_grace_period(&mut cfg)?,
            12 => toggle_declining_grace(&mut cfg)?,
            13 => set_declining_grace_limits(&mut cfg)?,
            14 => toggle_stint(&mut cfg)?,
            15 => set_stint_limits(&mut cfg)?,
            16 => toggle_autostart()?,
            17 => start_service()?,
            18 => stop_service()?,
            19 => pause_browsers_now(&mut cfg)?,
            20 => pause_browsers_for(&mut cfg)?,
            21 => enable_browsers_now(&mut cfg)?,
            22 => toggle_browser_lock(&mut cfg)?,
            23 => set_browser_behaviour(&mut cfg)?,
            24 => set_browser_list(&mut cfg)?,
            25 => {
                println!("Goodbye!");
                break;
            }
            _ => {}
        }

        println!();
    }

    Ok(())
}

fn print_current_settings(cfg: &Config) {
    println!("Current settings (LCT v{}):", env!("CARGO_PKG_VERSION"));
    println!(
        "  Daily budget: {}h {}m",
        cfg.time.daily_hours, cfg.time.daily_minutes
    );
    match read_state() {
        Some(_) if state_is_stale() => {
            println!("  Remaining today: daemon not running (state file is stale)")
        }
        Some(state) => {
            let status = if state.expired {
                if state.grace_remaining_seconds > 0 {
                    format!(
                        " (expired, relock in {})",
                        format_time(state.grace_remaining_seconds)
                    )
                } else {
                    " (expired)".to_string()
                }
            } else if state.on_break {
                " (on break)".to_string()
            } else if state.locked {
                " (paused, screen locked)".to_string()
            } else {
                String::new()
            };
            println!(
                "  Remaining today: {}{}",
                format_time(state.remaining_seconds),
                status
            );
            if state.on_break {
                println!(
                    "  Time until break finishes: {}",
                    format_time(state.break_remaining_seconds)
                );
            } else if state.stint_enabled {
                println!(
                    "  Time until next break: {}",
                    format_time(state.stint_remaining_seconds)
                );
            }
        }
        None => println!("  Remaining today: unknown (daemon not running?)"),
    }
    println!(
        "  Overlay: {} ({})",
        enabled_label(cfg.overlay.enabled),
        cfg.overlay.position
    );
    println!("  Audio cues: {}", enabled_label(cfg.audio.enabled));
    println!("  Expired unlock grace: {}s", cfg.lock.grace_seconds);
    if cfg.lock.decline_enabled {
        println!(
            "  Declining grace: enabled (floor {}s, recovery {})",
            cfg.lock.min_grace_seconds,
            format_seconds(cfg.lock.recovery_seconds)
        );
    } else {
        println!("  Declining grace: disabled");
    }
    if cfg.stint.enabled {
        println!(
            "  Maximum stint mode: enabled (max stint {}, min break {})",
            format_minutes(cfg.stint.max_stint_minutes),
            format_minutes(cfg.stint.min_break_minutes)
        );
    } else {
        println!("  Maximum stint mode: disabled");
    }
    if let Some(ref start) = cfg.time.earliest_start {
        println!("  Earliest start: {}", start);
    } else {
        println!("  Earliest start: disabled");
    }
    if cfg.browsers.enabled {
        println!(
            "  Browser lock: enabled ({}, {})",
            browser_mode_label(&cfg.browsers.mode),
            cfg.browsers.names.join(" ")
        );
        let gate = gate_status(&cfg.browsers);
        println!("  Browsers now: {}", gate.summary());
        if cfg.browsers.relock_temp_minutes > 0 {
            println!(
                "  Expiry resume: browsers back after {}",
                format_minutes(cfg.browsers.relock_temp_minutes)
            );
        }
    } else {
        println!("  Browser lock: disabled");
    }
    println!(
        "  Autostart service: {}",
        installed_label(service_path().exists())
    );
    println!(
        "  Lock screen timer: {}",
        installed_label(lockscreen_shell_override_dir().exists())
    );
    println!();
}

fn enabled_label(enabled: bool) -> &'static str {
    if enabled {
        "enabled"
    } else {
        "disabled"
    }
}

fn installed_label(installed: bool) -> &'static str {
    if installed {
        "installed"
    } else {
        "not installed"
    }
}

fn browser_mode_label(mode: &str) -> &'static str {
    match mode {
        "off" => "paused at login, stays paused",
        "on_expiry" => "pause when time expires, resume on reset",
        "disabled" => "never automatic",
        _ => "unknown mode",
    }
}

/// Live gate state for the configured browser list.
fn gate_status(cfg: &BrowserConfig) -> browser_gate::GateStatus {
    match browser_gate::Gate::new() {
        Ok(gate) => gate.status(&cfg.names),
        Err(_) => browser_gate::GateStatus {
            state: browser_gate::GateState::Unknown,
            blocked: Vec::new(),
            installed: Vec::new(),
            minutes_left: None,
            wake_at: None,
        },
    }
}

fn gate() -> Result<browser_gate::Gate> {
    browser_gate::Gate::new().context("Failed to open browser-gate paths")
}

fn browser_bin() -> String {
    find_binary("browser-gate")
}

fn pause_browsers_now(cfg: &mut Config) -> Result<()> {
    if cfg.browsers.names.is_empty() {
        anyhow::bail!("No browsers configured; use \"Set browser list\" first.");
    }
    let gate = gate()?;
    let status = gate.pause(&cfg.browsers.names, None, false, &browser_bin())?;
    println!("Browsers paused: {}", status.summary());
    if status.blocked.is_empty() {
        println!(
            "Warning: no override launchers were written. Check that the configured browsers exist in /usr/share/applications."
        );
    }
    Ok(())
}

fn pause_browsers_for(cfg: &mut Config) -> Result<()> {
    if cfg.browsers.names.is_empty() {
        anyhow::bail!("No browsers configured; use \"Set browser list\" first.");
    }
    let minutes: u64 = Input::new()
        .with_prompt("Pause browsers for how many minutes")
        .default(cfg.browsers.quick_minutes.max(1))
        .validate_with(|value: &u64| -> Result<(), &str> {
            if (1..=MAX_DAILY_MINUTES).contains(value) {
                Ok(())
            } else {
                Err("must be between 1 minute and 24 hours")
            }
        })
        .interact_text()?;

    let gate = gate()?;
    let status = gate.pause(&cfg.browsers.names, Some(minutes), false, &browser_bin())?;
    println!("Browsers paused for {}: {}", format_minutes(minutes), status.summary());
    cfg.browsers.quick_minutes = minutes;
    save_config(cfg)?;
    Ok(())
}

fn enable_browsers_now(cfg: &mut Config) -> Result<()> {
    let gate = gate()?;
    gate.resume(&cfg.browsers.names)?;
    println!("Browsers enabled.");
    Ok(())
}

fn toggle_browser_lock(cfg: &mut Config) -> Result<()> {
    if cfg.browsers.enabled {
        println!("\nBrowser lock is currently ENABLED ({}).", browser_mode_label(&cfg.browsers.mode));
        if Confirm::new()
            .with_prompt("Disable automatic browser lock?")
            .default(false)
            .interact()?
        {
            cfg.browsers.enabled = false;
            save_config(cfg)?;
            sync_browser_lock(cfg)?;
            println!("Browser lock disabled. Existing pause state was left as-is; use \"Enable browsers now\" to resume.");
        }
    } else {
        println!("\nBrowser lock is currently DISABLED.");
        if Confirm::new()
            .with_prompt("Enable automatic browser lock?")
            .default(true)
            .interact()?
        {
            cfg.browsers.enabled = true;
            save_config(cfg)?;
            sync_browser_lock(cfg)?;
            println!("Browser lock enabled ({}).", browser_mode_label(&cfg.browsers.mode));
        }
    }

    Ok(())
}

fn set_browser_behaviour(cfg: &mut Config) -> Result<()> {
    println!("\nBrowser lock behaviour");
    println!("  1) off       - pause at every login, stays paused until enabled");
    println!("  2) on_expiry - pause when the daily timer expires, resume on reset");
    println!("  3) disabled  - no automatic action (manual pause only)");

    let current = match cfg.browsers.mode.as_str() {
        "off" => 0,
        "on_expiry" => 1,
        _ => 2,
    };
    let idx = Select::new()
        .with_prompt("Choose behaviour")
        .items(&["off (pause at login)", "on_expiry", "disabled"])
        .default(current)
        .interact()?;
    cfg.browsers.mode = match idx {
        0 => "off".to_string(),
        1 => "on_expiry".to_string(),
        _ => "disabled".to_string(),
    };

    if cfg.browsers.mode == "on_expiry" {
        let minutes: u64 = Input::new()
            .with_prompt("Resume browsers automatically N minutes after expiry (0 = stay paused)")
            .default(cfg.browsers.relock_temp_minutes)
            .interact_text()?;
        cfg.browsers.relock_temp_minutes = minutes;
    }

    let pause_on_break = Confirm::new()
        .with_prompt("Pause browsers while a break is running?")
        .default(cfg.browsers.pause_on_break)
        .interact()?;
    cfg.browsers.pause_on_break = pause_on_break;

    if !cfg.browsers.enabled {
        let enable = Confirm::new()
            .with_prompt("Enable automatic browser lock now?")
            .default(true)
            .interact()?;
        cfg.browsers.enabled = enable;
    }

    save_config(cfg)?;
    sync_browser_lock(cfg)?;
    println!("Browser lock behaviour set to: {}", browser_mode_label(&cfg.browsers.mode));
    Ok(())
}

fn set_browser_list(cfg: &mut Config) -> Result<()> {
    println!("\nCurrently configured browsers: {}", cfg.browsers.names.join(" "));
    println!("Enter browser names separated by spaces (e.g. firefox chromium).");
    println!("Names must match a .desktop file in /usr/share/applications.");

    let raw: String = Input::new()
        .with_prompt("Browser list")
        .default(cfg.browsers.names.join(" "))
        .interact_text()?;

    let names: Vec<String> = raw
        .split_whitespace()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        anyhow::bail!("browser list cannot be empty");
    }
    for name in &names {
        if !plasma_app_exists(name) {
            println!("Warning: /usr/share/applications/{name}.desktop does not exist; it will be skipped.");
        }
    }

    cfg.browsers.names = names;
    save_config(cfg)?;
    sync_browser_lock(cfg)?;
    println!("Browser list set to: {}", cfg.browsers.names.join(" "));
    Ok(())
}

fn plasma_app_exists(name: &str) -> bool {
    Path::new("/usr/share/applications")
        .join(format!("{name}.desktop"))
        .exists()
}

/// Installs or removes the login-time pause unit based on the configured mode.
fn sync_browser_lock(cfg: &Config) -> Result<()> {
    if !cfg.browsers.enabled || cfg.browsers.mode != "off" {
        remove_browser_lock_unit()?;
        return Ok(());
    }
    install_browser_lock_unit(cfg)
}

fn browser_lock_service_name() -> &'static str {
    "browser-gate-lock.service"
}

fn browser_lock_service_path() -> PathBuf {
    systemd_user_dir().join(browser_lock_service_name())
}

fn install_browser_lock_unit(cfg: &Config) -> Result<()> {
    fs::create_dir_all(systemd_user_dir()).context("Failed to create systemd user directory")?;
    let bin = browser_bin();
    let names = cfg
        .browsers
        .names
        .iter()
        .map(|n| format!("--browser {n}"))
        .collect::<Vec<_>>()
        .join(" ");

    let service_content = format!(
        r#"[Unit]
Description=Pause browsers at login (browser-gate)
ConditionPathExists={bin}
Before=graphical-session.target plasma-workspace.target plasma-workspace-wayland.target

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart={bin} off {names}
SuccessExitStatus=1
TimeoutStartSec=30

[Install]
WantedBy=default.target graphical-session-pre.target
"#,
    );

    fs::write(browser_lock_service_path(), service_content)
        .context("Failed to write browser lock service")?;
    run_systemctl(&["daemon-reload"])?;
    run_systemctl(&["enable", browser_lock_service_name()])?;
    Ok(())
}

fn remove_browser_lock_unit() -> Result<()> {
    let path = browser_lock_service_path();
    if path.exists() {
        let _ = run_systemctl(&["disable", "--now", browser_lock_service_name()]);
        fs::remove_file(&path).context("Failed to remove browser lock service")?;
        run_systemctl(&["daemon-reload"])?;
    }
    Ok(())
}

fn have_break_now() -> Result<()> {
    let minutes: u64 = Input::new()
        .with_prompt("Break duration (minutes)")
        .default(15)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if (1..=MAX_DAILY_MINUTES).contains(value) {
                Ok(())
            } else {
                Err("break must be between 1 minute and 24 hours")
            }
        })
        .interact_text()?;

    write_break_request(minutes.saturating_mul(60))?;
    println!(
        "Requested a {} break. The daemon will lock the screen when it consumes the request.",
        format_minutes(minutes)
    );
    if read_state().is_none() || state_is_stale() {
        println!(
            "Note: the daemon does not appear to be running; start the service if the break does not begin."
        );
    }
    Ok(())
}

fn set_daily_budget(cfg: &mut Config) -> Result<()> {
    println!(
        "\nCurrent budget: {}h {}m",
        cfg.time.daily_hours, cfg.time.daily_minutes
    );
    let hours: u64 = Input::new()
        .with_prompt("Daily hours")
        .default(cfg.time.daily_hours)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if *value <= 24 {
                Ok(())
            } else {
                Err("hours must be 0-24")
            }
        })
        .interact_text()?;
    let minutes: u64 = Input::new()
        .with_prompt("Daily minutes")
        .default(cfg.time.daily_minutes)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if *value < 60 {
                Ok(())
            } else {
                Err("minutes must be 0-59")
            }
        })
        .interact_text()?;

    let total_minutes = hours.saturating_mul(60).saturating_add(minutes);
    if !(1..=MAX_DAILY_MINUTES).contains(&total_minutes) {
        anyhow::bail!("daily budget must be between 1 minute and 24 hours");
    }

    cfg.time.daily_hours = hours;
    cfg.time.daily_minutes = minutes;
    save_config(cfg)?;
    println!("Budget set to: {hours}h {minutes}m");
    Ok(())
}

fn set_earliest_start(cfg: &mut Config) -> Result<()> {
    println!("\nEarliest start gate: before this time the machine is on break.");
    if let Some(ref start) = cfg.time.earliest_start {
        println!("  Currently set to: {}", start);
    } else {
        println!("  Currently: disabled");
    }

    if Confirm::new()
        .with_prompt("Enable earliest start gate?")
        .default(cfg.time.earliest_start.is_some())
        .interact()?
    {
        let time: String = Input::new()
            .with_prompt("Earliest start time (HH:MM, e.g. 08:00)")
            .default(
                cfg.time
                    .earliest_start
                    .clone()
                    .unwrap_or_else(|| "08:00".to_string()),
            )
            .validate_with(|value: &String| -> Result<(), &str> {
                let parts: Vec<&str> = value.split(':').collect();
                if parts.len() != 2 {
                    return Err("format must be HH:MM");
                }
                let h: u64 = match parts[0].parse() {
                    Ok(v) if v <= 23 => v,
                    _ => return Err("hours must be 0-23"),
                };
                let m: u64 = match parts[1].parse() {
                    Ok(v) if v <= 59 => v,
                    _ => return Err("minutes must be 0-59"),
                };
                let _ = h;
                let _ = m;
                Ok(())
            })
            .interact_text()?;

        cfg.time.earliest_start = Some(time);
        save_config(cfg)?;
        println!("Earliest start set.");
    } else {
        cfg.time.earliest_start = None;
        save_config(cfg)?;
        println!("Earliest start gate disabled.");
    }
    Ok(())
}

fn set_overlay_position(cfg: &mut Config) -> Result<()> {
    println!("\nCurrent position: {}", cfg.overlay.position);
    let positions = vec!["top-right", "top-left", "bottom-right", "bottom-left"];
    let default_idx = positions
        .iter()
        .position(|p| *p == cfg.overlay.position)
        .unwrap_or(0);
    let idx = Select::new()
        .with_prompt("Select position")
        .items(&positions)
        .default(default_idx)
        .interact()?;
    cfg.overlay.position = positions[idx].to_string();
    save_config(cfg)?;
    sync_overlay_autostart(cfg)?;
    println!("Position set to: {}", cfg.overlay.position);
    Ok(())
}

fn toggle_overlay(cfg: &mut Config) -> Result<()> {
    cfg.overlay.enabled = Confirm::new()
        .with_prompt("Show countdown overlay?")
        .default(cfg.overlay.enabled)
        .interact()?;
    save_config(cfg)?;
    sync_overlay_autostart(cfg)?;
    if !cfg.overlay.enabled {
        stop_overlay_now()?;
    }
    println!("Overlay enabled: {}", cfg.overlay.enabled);
    Ok(())
}

fn toggle_audio(cfg: &mut Config) -> Result<()> {
    cfg.audio.enabled = Confirm::new()
        .with_prompt("Enable audio cues?")
        .default(cfg.audio.enabled)
        .interact()?;
    save_config(cfg)?;
    println!("Audio enabled: {}", cfg.audio.enabled);
    Ok(())
}

fn test_time_alert() -> Result<()> {
    println!("Testing time alert...");
    if run_audio_command("espeak-ng", &["Limit Computer Time audio test"])
        || run_audio_command("spd-say", &["Limit Computer Time audio test"])
    {
        println!("Time alert command started.");
    } else {
        println!("Time alert failed. Install espeak-ng or speech-dispatcher.");
    }

    Ok(())
}

fn test_alarm() -> Result<()> {
    println!("Testing alarm...");
    if test_alarm_sound() {
        println!("Alarm test command started.");
    } else {
        println!("Alarm test failed. Install pipewire-utils, pulseaudio-utils, or libcanberra.");
    }

    Ok(())
}

fn test_lock() -> Result<()> {
    if lock_screen_now() {
        println!("Lock command sent.");
    } else {
        println!("Lock command failed. Tried qdbus6, qdbus, and loginctl.");
    }

    Ok(())
}

fn install_lock_screen_timer() -> Result<()> {
    let source_package = plasma_desktop_shell_source_dir();
    if !source_package.exists() {
        anyhow::bail!(
            "Plasma desktop shell package not found at {}",
            source_package.display()
        );
    }

    remove_legacy_lockscreen_package()?;

    let target_package = lockscreen_shell_override_dir();
    if target_package.exists() {
        fs::remove_dir_all(&target_package).with_context(|| {
            format!(
                "Failed to remove old Plasma shell override at {}",
                target_package.display()
            )
        })?;
    }

    copy_dir_all(&source_package, &target_package).with_context(|| {
        format!(
            "Failed to copy Plasma desktop shell package from {}",
            source_package.display()
        )
    })?;

    let lockscreen_dir = target_package.join("contents").join("lockscreen");
    write_lct_timer_qml(&lockscreen_dir)?;
    inject_lct_timer(&lockscreen_dir.join("LockScreenUi.qml"))?;
    install_qml_xhr_env()?;
    refresh_kde_package_cache();

    println!(
        "Installed user-local Plasma shell override at {}.",
        target_package.display()
    );
    println!(
        "Injected timer into {}.",
        lockscreen_dir.join("LockScreenUi.qml").display()
    );
    println!(
        "Wrote {} to allow QML to read state.json on the lock screen.",
        qml_xhr_env_path().display()
    );
    println!("Log out and back in once for the environment change to take effect, then lock the screen to test.");

    Ok(())
}

fn remove_lock_screen_timer() -> Result<()> {
    let target_package = lockscreen_shell_override_dir();
    if target_package.exists() {
        fs::remove_dir_all(&target_package).with_context(|| {
            format!(
                "Failed to remove Plasma shell override at {}",
                target_package.display()
            )
        })?;
        println!("Removed lock screen timer package.");
    } else {
        println!("Lock screen timer package is not installed.");
    }

    remove_legacy_lockscreen_package()?;
    remove_qml_xhr_env()?;
    refresh_kde_package_cache();

    println!("If Plasma has cached the shell package, log out and back in once.");
    Ok(())
}

fn qml_xhr_env_dir() -> PathBuf {
    home_dir().join(".config").join("environment.d")
}

fn qml_xhr_env_path() -> PathBuf {
    qml_xhr_env_dir().join(QML_XHR_ENV_FILE)
}

fn install_qml_xhr_env() -> Result<()> {
    let dir = qml_xhr_env_dir();
    fs::create_dir_all(&dir)
        .with_context(|| format!("Failed to create {}", dir.display()))?;
    fs::write(
        qml_xhr_env_path(),
        "QML_XHR_ALLOW_FILE_READ=1\n",
    )
    .with_context(|| format!("Failed to write {}", qml_xhr_env_path().display()))
}

fn remove_qml_xhr_env() -> Result<()> {
    let path = qml_xhr_env_path();
    if path.exists() {
        fs::remove_file(&path)
            .with_context(|| format!("Failed to remove {}", path.display()))?;
    }
    Ok(())
}

fn check_dependencies() {
    let mut missing: Vec<String> = Vec::new();

    for bin in ["systemctl", "loginctl"] {
        if which(bin).is_none() {
            missing.push(format!("{bin} (required)"));
        }
    }

    if which("qdbus6").is_none() && which("qdbus").is_none() {
        missing.push("qdbus6 or qdbus (Arch: qt6-tools) — required for lock control".to_string());
    }

    for lib in ["libgtk-layer-shell.so.0", "libgtk-3.so.0"] {
        if !shared_lib_available(lib) {
            let pkg = match lib {
                "libgtk-layer-shell.so.0" => "gtk-layer-shell",
                "libgtk-3.so.0" => "gtk3",
                _ => "",
            };
            missing.push(format!("{lib} (Arch: {pkg}) — required for timer-overlay"));
        }
    }

    if which("pw-play").is_none()
        && which("paplay").is_none()
        && which("canberra-gtk-play").is_none()
    {
        missing.push(
            "pw-play, paplay, or canberra-gtk-play (Arch: pipewire / libpulse / libcanberra-gstreamer) — needed for audio cues"
                .to_string(),
        );
    }

    if missing.is_empty() {
        return;
    }

    println!("Warning: missing dependencies detected:");
    for entry in &missing {
        println!("  - {entry}");
    }
    println!();
}

fn which(program: &str) -> Option<PathBuf> {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {program}"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if path.is_empty() {
                    None
                } else {
                    Some(PathBuf::from(path))
                }
            } else {
                None
            }
        })
}

fn shared_lib_available(name: &str) -> bool {
    if let Ok(output) = Command::new("ldconfig").arg("-p").output() {
        if output.status.success()
            && String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.trim_start().starts_with(name))
        {
            return true;
        }
    }

    for dir in ["/usr/lib", "/usr/lib64", "/lib", "/lib64"] {
        if Path::new(dir).join(name).exists() {
            return true;
        }
    }

    false
}

fn run_audio_command(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

fn test_alarm_sound() -> bool {
    play_sound_file("/usr/share/sounds/ocean/stereo/alarm-clock-elapsed.oga")
        || play_sound_file("/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga")
        || play_sound_file("/usr/share/sounds/freedesktop/stereo/dialog-warning.oga")
        || run_audio_command("canberra-gtk-play", &["-i", "alarm-clock-elapsed"])
        || run_audio_command("canberra-gtk-play", &["-i", "dialog-warning"])
        || run_audio_command("canberra-gtk-play", &["-i", "bell"])
}

fn play_sound_file(path: &str) -> bool {
    if !Path::new(path).exists() {
        return false;
    }

    run_audio_command("pw-play", &[path]) || run_audio_command("paplay", &[path])
}

fn lock_screen_now() -> bool {
    for program in ["qdbus6", "qdbus"] {
        if Command::new(program)
            .args([
                "org.freedesktop.ScreenSaver",
                "/ScreenSaver",
                "org.freedesktop.ScreenSaver.Lock",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
        {
            return true;
        }
    }

    Command::new("loginctl")
        .arg("lock-session")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn set_grace_period(cfg: &mut Config) -> Result<()> {
    println!("\nCurrent grace period: {} seconds", cfg.lock.grace_seconds);
    let seconds: u64 = Input::new()
        .with_prompt("Seconds before relock after expired unlock")
        .default(cfg.lock.grace_seconds)
        .interact_text()?;
    cfg.lock.grace_seconds = seconds;
    save_config(cfg)?;
    println!("Grace period set to: {seconds} seconds");
    Ok(())
}

fn toggle_declining_grace(cfg: &mut Config) -> Result<()> {
    cfg.lock.decline_enabled = Confirm::new()
        .with_prompt("Enable declining grace (grace halves each time you unlock within it)?")
        .default(cfg.lock.decline_enabled)
        .interact()?;

    if cfg.lock.decline_enabled {
        println!(
            "Declining grace enabled: starts at {}s, halves toward a {}s floor, recovers one step after {} locked.",
            cfg.lock.grace_seconds,
            cfg.lock.min_grace_seconds,
            format_seconds(cfg.lock.recovery_seconds)
        );
        println!("Use \"Set declining grace limits\" to change the floor and recovery time.");
    } else {
        println!("Declining grace disabled; grace stays a flat {}s.", cfg.lock.grace_seconds);
    }

    save_config(cfg)?;
    Ok(())
}

fn set_declining_grace_limits(cfg: &mut Config) -> Result<()> {
    println!(
        "\nGrace halves from the max ({}s) down to a floor, then recovers one bracket after staying locked a while.",
        cfg.lock.grace_seconds
    );

    let floor: u64 = Input::new()
        .with_prompt("Minimum grace floor (seconds)")
        .default(cfg.lock.min_grace_seconds)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if *value >= 1 {
                Ok(())
            } else {
                Err("floor must be at least 1 second")
            }
        })
        .interact_text()?;

    let recovery: u64 = Input::new()
        .with_prompt("Recovery time: seconds locked to step grace back up one bracket")
        .default(cfg.lock.recovery_seconds)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if *value >= 1 {
                Ok(())
            } else {
                Err("recovery time must be at least 1 second")
            }
        })
        .interact_text()?;

    cfg.lock.min_grace_seconds = floor;
    cfg.lock.recovery_seconds = recovery;
    save_config(cfg)?;
    println!(
        "Declining grace floor set to {}s, recovery set to {}.",
        floor,
        format_seconds(recovery)
    );
    if !cfg.lock.decline_enabled {
        println!("Note: declining grace is currently disabled; enable it to apply these.");
    }
    Ok(())
}

fn toggle_stint(cfg: &mut Config) -> Result<()> {
    cfg.stint.enabled = Confirm::new()
        .with_prompt("Enable maximum stint mode (forced breaks)?")
        .default(cfg.stint.enabled)
        .interact()?;

    if cfg.stint.enabled {
        println!(
            "Maximum stint mode enabled: max stint {}, minimum break {}.",
            format_minutes(cfg.stint.max_stint_minutes),
            format_minutes(cfg.stint.min_break_minutes)
        );
        println!("Use \"Set maximum stint and minimum break\" to change these.");
    } else {
        println!("Maximum stint mode disabled.");
    }

    save_config(cfg)?;
    Ok(())
}

fn set_stint_limits(cfg: &mut Config) -> Result<()> {
    println!(
        "\nCurrent maximum stint: {} (suggested 2h)",
        format_minutes(cfg.stint.max_stint_minutes)
    );
    let max_stint: u64 = Input::new()
        .with_prompt("Maximum continuous stint (minutes)")
        .default(cfg.stint.max_stint_minutes)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if (1..=MAX_DAILY_MINUTES).contains(value) {
                Ok(())
            } else {
                Err("stint must be between 1 minute and 24 hours")
            }
        })
        .interact_text()?;

    println!(
        "Current minimum break: {} (suggested 1h)",
        format_minutes(cfg.stint.min_break_minutes)
    );
    let min_break: u64 = Input::new()
        .with_prompt("Minimum break (minutes)")
        .default(cfg.stint.min_break_minutes)
        .validate_with(|value: &u64| -> Result<(), &str> {
            if (1..=MAX_DAILY_MINUTES).contains(value) {
                Ok(())
            } else {
                Err("break must be between 1 minute and 24 hours")
            }
        })
        .interact_text()?;

    cfg.stint.max_stint_minutes = max_stint;
    cfg.stint.min_break_minutes = min_break;
    save_config(cfg)?;
    println!(
        "Maximum stint set to {}, minimum break set to {}.",
        format_minutes(max_stint),
        format_minutes(min_break)
    );
    if !cfg.stint.enabled {
        println!("Note: maximum stint mode is currently disabled; enable it to apply these.");
    }
    Ok(())
}

fn toggle_autostart() -> Result<()> {
    if service_path().exists() {
        println!("\nAutostart is currently ENABLED.");
        if Confirm::new()
            .with_prompt("Disable autostart?")
            .default(false)
            .interact()?
        {
            remove_autostart()?;
            println!("Autostart disabled.");
        }
    } else {
        println!("\nAutostart is currently DISABLED.");
        if Confirm::new()
            .with_prompt("Enable autostart?")
            .default(true)
            .interact()?
        {
            install_autostart(&load_config())?;
            println!("Autostart enabled.");
        }
    }

    Ok(())
}

fn config_dir() -> PathBuf {
    home_dir().join(".config").join(CONFIG_DIR)
}

fn config_path() -> PathBuf {
    config_dir().join(CONFIG_FILE)
}

fn load_config() -> Config {
    match fs::read_to_string(config_path()) {
        Ok(content) => toml::from_str::<Config>(&content).unwrap_or_else(|e| {
            eprintln!("Warning: failed to parse config: {e}. Using defaults.");
            Config::default()
        }),
        Err(_) => Config::default(),
    }
}

fn save_config(cfg: &Config) -> Result<()> {
    fs::create_dir_all(config_dir()).context("Failed to create config directory")?;
    let content = toml::to_string_pretty(cfg).context("Failed to serialize config")?;
    fs::write(config_path(), content).context("Failed to write config file")?;
    Ok(())
}

fn systemd_user_dir() -> PathBuf {
    home_dir().join(".config").join("systemd").join("user")
}

fn autostart_dir() -> PathBuf {
    home_dir().join(".config").join("autostart")
}

fn service_path() -> PathBuf {
    systemd_user_dir().join(SERVICE_NAME)
}

fn overlay_desktop_path() -> PathBuf {
    autostart_dir().join(OVERLAY_DESKTOP_FILE)
}

fn state_path() -> PathBuf {
    config_dir().join("state.json")
}

fn break_request_path() -> PathBuf {
    config_dir().join(BREAK_REQUEST_FILE)
}

fn write_break_request(break_seconds: u64) -> Result<()> {
    fs::create_dir_all(config_dir()).context("Failed to create config directory")?;
    let request = BreakRequest { break_seconds };
    let content =
        serde_json::to_string_pretty(&request).context("Failed to serialize break request")?;
    let path = break_request_path();
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, content).context("Failed to write break request")?;
    fs::rename(tmp, path).context("Failed to replace break request")
}

fn overlay_pid_path() -> PathBuf {
    config_dir().join(OVERLAY_PID_FILE)
}

fn plasma_user_shells_dir() -> PathBuf {
    home_dir()
        .join(".local")
        .join("share")
        .join("plasma")
        .join("shells")
}

fn lockscreen_shell_override_dir() -> PathBuf {
    plasma_user_shells_dir().join(PLASMA_DESKTOP_SHELL_PACKAGE)
}

fn legacy_lockscreen_package_dir() -> PathBuf {
    home_dir()
        .join(".local")
        .join("share")
        .join("plasma")
        .join("look-and-feel")
        .join(LEGACY_LCT_LOCKSCREEN_PACKAGE)
}

fn plasma_desktop_shell_source_dir() -> PathBuf {
    PathBuf::from("/usr/share/plasma/shells").join(PLASMA_DESKTOP_SHELL_PACKAGE)
}

fn remove_legacy_lockscreen_package() -> Result<()> {
    let legacy_package = legacy_lockscreen_package_dir();
    if legacy_package.exists() {
        fs::remove_dir_all(&legacy_package).with_context(|| {
            format!(
                "Failed to remove legacy lock screen package at {}",
                legacy_package.display()
            )
        })?;
    }

    Ok(())
}

fn refresh_kde_package_cache() {
    let _ = Command::new("kbuildsycoca6")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn copy_dir_all(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target)
        .with_context(|| format!("Failed to create directory {}", target.display()))?;

    for entry in fs::read_dir(source)
        .with_context(|| format!("Failed to read directory {}", source.display()))?
    {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let source_path = entry.path();
        let target_path = target.join(entry.file_name());

        if file_type.is_dir() {
            copy_dir_all(&source_path, &target_path)?;
        } else if file_type.is_file() {
            fs::copy(&source_path, &target_path).with_context(|| {
                format!(
                    "Failed to copy {} to {}",
                    source_path.display(),
                    target_path.display()
                )
            })?;
        }
    }

    Ok(())
}

fn write_lct_timer_qml(lockscreen_dir: &Path) -> Result<()> {
    let state_url = path_to_file_url(&state_path());
    let qml = format!(
        r#"/*
    SPDX-FileCopyrightText: 2026 Limit Computer Time contributors

    SPDX-License-Identifier: AGPL-3.0-or-later
*/

import QtQuick

Item {{
    id: lctTimer

    readonly property string stateUrl: "{state_url}"
    property string mainText: "LCT"
    property string subText: "waiting for state"

    implicitWidth: timerColumn.implicitWidth
    implicitHeight: timerColumn.implicitHeight

    function pad(value) {{
        return value < 10 ? "0" + value : "" + value;
    }}

    function formatDuration(totalSeconds) {{
        const seconds = Math.max(0, Number(totalSeconds || 0));
        const hours = Math.floor(seconds / 3600);
        const minutes = Math.floor((seconds % 3600) / 60);
        const remainingSeconds = Math.floor(seconds % 60);
        return pad(hours) + ":" + pad(minutes) + ":" + pad(remainingSeconds);
    }}

    function refresh() {{
        const xhr = new XMLHttpRequest();
        try {{
            xhr.open("GET", stateUrl, false);
            xhr.send();
            if (xhr.status !== 0 && xhr.status !== 200) {{
                mainText = "LCT";
                subText = "state unavailable";
                return;
            }}

            const state = JSON.parse(xhr.responseText);
            const nowSeconds = Math.floor(Date.now() / 1000);
            if (state.updated_at && nowSeconds - state.updated_at > 10) {{
                mainText = "LCT";
                subText = "daemon stopped";
                return;
            }}
            if (state.expired) {{
                mainText = "TIME EXPIRED";
                subText = state.message || "locked until reset";
            }} else if (state.on_break) {{
                mainText = "BREAK " + formatDuration(state.break_remaining_seconds);
                subText = state.message || "break time";
            }} else {{
                mainText = formatDuration(state.remaining_seconds);
                subText = state.locked ? "paused while locked" : (state.message || "remaining");
            }}
        }} catch (error) {{
            mainText = "LCT";
            subText = "read error";
        }}
    }}

    Column {{
        id: timerColumn
        spacing: 2

        Text {{
            text: lctTimer.mainText
            color: "white"
            font.family: "monospace"
            font.pixelSize: 28
            font.bold: true
            horizontalAlignment: Text.AlignRight
            style: Text.Outline
            styleColor: "black"
        }}

        Text {{
            text: lctTimer.subText
            color: "white"
            opacity: 0.86
            font.pixelSize: 12
            horizontalAlignment: Text.AlignRight
            anchors.right: parent.right
            style: Text.Outline
            styleColor: "black"
        }}
    }}

    Timer {{
        interval: 1000
        // Stop polling while the timer is faded out on an idle/black screen.
        running: lctTimer.visible
        repeat: true
        triggeredOnStart: true
        onTriggered: lctTimer.refresh()
    }}
}}
"#
    );

    fs::create_dir_all(lockscreen_dir).context("Failed to create lock screen directory")?;
    fs::write(lockscreen_dir.join("LctTimer.qml"), qml).context("Failed to write LctTimer.qml")
}

fn inject_lct_timer(lock_screen_ui_path: &Path) -> Result<()> {
    const BEGIN: &str = "        // LCT_LOCKSCREEN_TIMER_BEGIN";
    const END: &str = "        // LCT_LOCKSCREEN_TIMER_END";
    const INSERT_BEFORE: &str = "        VirtualKeyboardLoader {";

    let mut content = fs::read_to_string(lock_screen_ui_path).with_context(|| {
        format!(
            "Failed to read lock screen QML file {}",
            lock_screen_ui_path.display()
        )
    })?;

    if let (Some(start), Some(end)) = (content.find(BEGIN), content.find(END)) {
        let end = end + END.len();
        content.replace_range(start..end, "");
    }

    let injection = r#"        // LCT_LOCKSCREEN_TIMER_BEGIN
        LctTimer {
            z: 2
            // Fade out with the rest of the lock screen UI when idle so the
            // timer does not stay lit on a black screen (OLED burn-in).
            opacity: lockScreenRoot.uiVisible ? 1 : 0
            visible: opacity > 0
            Behavior on opacity {
                OpacityAnimator {
                    duration: Kirigami.Units.veryLongDuration * 2
                    easing.type: Easing.InOutQuad
                }
            }
            anchors {
                right: parent.right
                bottom: parent.bottom
                rightMargin: Kirigami.Units.gridUnit * 2
                bottomMargin: Kirigami.Units.gridUnit * 3
            }
        }
        // LCT_LOCKSCREEN_TIMER_END

"#;

    let Some(pos) = content.find(INSERT_BEFORE) else {
        anyhow::bail!(
            "Could not find insertion point in {}",
            lock_screen_ui_path.display()
        );
    };
    content.insert_str(pos, injection);

    fs::write(lock_screen_ui_path, content).with_context(|| {
        format!(
            "Failed to write lock screen QML file {}",
            lock_screen_ui_path.display()
        )
    })
}

fn path_to_file_url(path: &Path) -> String {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let escaped = absolute
        .to_string_lossy()
        .replace('%', "%25")
        .replace(' ', "%20")
        .replace('"', "%22");
    format!("file://{escaped}")
}

fn install_autostart(cfg: &Config) -> Result<()> {
    fs::create_dir_all(systemd_user_dir()).context("Failed to create systemd user directory")?;
    let bin = find_binary("lct");

    let service_content = format!(
        r#"[Unit]
Description=Limit Computer Time
After=graphical-session.target

[Service]
ExecStart={bin}
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
"#,
    );

    fs::write(service_path(), service_content).context("Failed to write systemd service")?;
    sync_overlay_autostart(cfg)?;
    run_systemctl(&["daemon-reload"])?;
    run_systemctl(&["enable", "--now", SERVICE_NAME])?;
    start_overlay_now(cfg)?;
    Ok(())
}

fn remove_autostart() -> Result<()> {
    if service_path().exists() {
        let _ = run_systemctl(&["disable", "--now", SERVICE_NAME]);
        fs::remove_file(service_path()).context("Failed to remove systemd service")?;
        run_systemctl(&["daemon-reload"])?;
    }

    remove_overlay_autostart()?;
    Ok(())
}

fn start_service() -> Result<()> {
    let cfg = load_config();
    if !service_path().exists() {
        install_autostart(&cfg)?;
    } else {
        sync_overlay_autostart(&cfg)?;
        run_systemctl(&["daemon-reload"])?;
        run_systemctl(&["start", SERVICE_NAME])?;
        start_overlay_now(&cfg)?;
    }
    println!("Service started.");
    Ok(())
}

fn stop_service() -> Result<()> {
    stop_overlay_now()?;

    // Keep going if the unit is missing or the stop fails: a daemon started
    // outside systemd still needs to be killed below either way.
    if let Err(e) = run_systemctl(&["stop", SERVICE_NAME]) {
        eprintln!("Note: {e}");
    }

    // Stopping the unit is not proof the daemon is gone — an lct launched
    // outside systemd survives `systemctl stop` and keeps enforcing.
    let leftovers = kill_leftover_daemons();
    if leftovers.is_empty() {
        println!("Service stopped; no lct daemon is running.");
    } else {
        let list = leftovers
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        println!("Warning: an lct daemon is still running (pid {list}) and could not be killed.");
    }

    if service_path().exists() {
        println!(
            "Note: autostart is still enabled, so the service starts again at next login. \
Use \"Enable/disable autostart service\" to turn that off."
        );
    }
    Ok(())
}

/// Kill any lct daemon owned by this user, whether or not systemd started it.
/// Returns the PIDs that survived (empty when everything is dead).
fn kill_leftover_daemons() -> Vec<u32> {
    let mut pids = pgrep_own("lct");

    for signal in ["-TERM", "-KILL"] {
        if pids.is_empty() {
            break;
        }
        for pid in &pids {
            let _ = Command::new("kill")
                .args([signal, &pid.to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        thread::sleep(Duration::from_millis(800));
        pids = pgrep_own("lct");
    }

    pids
}

/// PIDs of processes with exactly this name belonging to the current user.
fn pgrep_own(name: &str) -> Vec<u32> {
    let mut command = Command::new("pgrep");
    command.args(["-x", name]);
    if let Ok(user) = std::env::var("USER") {
        command.args(["-u", &user]);
    }

    command
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter_map(|line| line.trim().parse().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn run_systemctl(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .context("Failed to run systemctl --user")?;

    if !status.success() {
        anyhow::bail!("systemctl --user {} failed", args.join(" "));
    }

    Ok(())
}

fn find_binary(name: &str) -> String {
    if let Ok(current) = std::env::current_exe() {
        if let Some(dir) = current.parent() {
            let sibling = dir.join(name);
            if sibling.exists() {
                return sibling.to_string_lossy().into_owned();
            }
        }
    }

    name.to_string()
}

fn sync_overlay_autostart(cfg: &Config) -> Result<()> {
    if !service_path().exists() {
        return Ok(());
    }

    if cfg.overlay.enabled {
        install_overlay_autostart(cfg)
    } else {
        remove_overlay_autostart()
    }
}

fn install_overlay_autostart(cfg: &Config) -> Result<()> {
    fs::create_dir_all(autostart_dir()).context("Failed to create XDG autostart directory")?;

    let bin = find_binary("timer-overlay");
    let exec = [
        quote_desktop_arg(&bin),
        "--state-file".to_string(),
        quote_desktop_arg(&state_path().to_string_lossy()),
        "--position".to_string(),
        quote_desktop_arg(&cfg.overlay.position),
    ]
    .join(" ");

    let desktop_content = format!(
        r#"[Desktop Entry]
Type=Application
Name=Limit Computer Time Overlay
Comment=Countdown overlay for Limit Computer Time
Exec={exec}
Terminal=false
Hidden=false
NoDisplay=true
X-KDE-autostart-after=panel
"#
    );

    fs::write(overlay_desktop_path(), desktop_content)
        .context("Failed to write overlay autostart desktop entry")
}

fn start_overlay_now(cfg: &Config) -> Result<()> {
    if !cfg.overlay.enabled {
        return Ok(());
    }

    if std::env::var_os("WAYLAND_DISPLAY").is_none() {
        println!(
            "Overlay autostart installed, but no WAYLAND_DISPLAY is present in this shell. \
Start it from a Plasma terminal now, or log out and back in to let Plasma start it."
        );
        return Ok(());
    }

    stop_overlay_now()?;

    let bin = find_binary("timer-overlay");
    let child = Command::new(&bin)
        .arg("--state-file")
        .arg(state_path())
        .arg("--position")
        .arg(&cfg.overlay.position)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to start timer-overlay now ({bin})"))?;

    fs::create_dir_all(config_dir()).context("Failed to create config directory")?;
    fs::write(overlay_pid_path(), child.id().to_string()).context("Failed to write overlay PID")?;
    println!("Overlay started in the current Wayland session.");
    Ok(())
}

fn stop_overlay_now() -> Result<()> {
    let path = overlay_pid_path();
    if let Ok(pid) = fs::read_to_string(&path)
        .unwrap_or_default()
        .trim()
        .parse::<u32>()
    {
        if process_is_running(pid) {
            let _ = Command::new("kill")
                .arg(pid.to_string())
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    let _ = Command::new("pkill")
        .args(["-x", "timer-overlay"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = fs::remove_file(path);
    Ok(())
}

fn process_is_running(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn remove_overlay_autostart() -> Result<()> {
    let path = overlay_desktop_path();
    if path.exists() {
        fs::remove_file(path).context("Failed to remove overlay autostart desktop entry")?;
    }
    Ok(())
}

fn quote_desktop_arg(arg: &str) -> String {
    if arg
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '/' | '.' | '_' | '-' | ':'))
    {
        return arg.to_string();
    }

    let escaped = arg.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsers_section_survives_toml_roundtrip() {
        let mut cfg = Config::default();
        cfg.browsers.enabled = true;
        cfg.browsers.mode = "on_expiry".to_string();
        cfg.browsers.names = vec!["firefox".to_string(), "librewolf".to_string()];
        cfg.browsers.relock_temp_minutes = 15;
        cfg.browsers.pause_on_break = false;

        let written = toml::to_string_pretty(&cfg).expect("serialize");
        assert!(written.contains("[browsers]"), "section missing:\n{written}");

        let parsed: Config = toml::from_str(&written).expect("parse");
        assert!(parsed.browsers.enabled);
        assert_eq!(parsed.browsers.mode, "on_expiry");
        assert_eq!(parsed.browsers.names.len(), 2);
        assert_eq!(parsed.browsers.relock_temp_minutes, 15);
        assert!(!parsed.browsers.pause_on_break);
    }

    #[test]
    fn config_without_browsers_section_loads_with_defaults() {
        // A config written by the older 1.0.7 daemon has no [browsers] section.
        let legacy = r#"
version = 1
[time]
daily_hours = 2
daily_minutes = 30
[lock]
grace_seconds = 30
[stint]
enabled = true
max_stint_minutes = 60
"#;
        let cfg: Config = toml::from_str(legacy).expect("legacy config must load");
        assert_eq!(cfg.time.daily_hours, 2);
        assert_eq!(cfg.lock.grace_seconds, 30);
        assert!(cfg.stint.enabled);
        // defaults fill in
        assert!(!cfg.browsers.enabled);
        assert_eq!(cfg.browsers.mode, "off");
        assert_eq!(cfg.browsers.names, vec!["firefox".to_string(), "chromium".to_string()]);
        assert!(cfg.browsers.pause_on_break);
    }

    #[test]
    fn unknown_browser_keys_from_newer_version_are_ignored() {
        let newer = r#"
version = 1
[browsers]
enabled = true
mode = "off"
names = ["firefox"]
some_future_key = 42
"#;
        let cfg: Config = toml::from_str(newer).expect("forward-compatible");
        assert!(cfg.browsers.enabled);
        assert_eq!(cfg.browsers.names, vec!["firefox".to_string()]);
    }
}
