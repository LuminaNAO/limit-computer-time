use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use dialoguer::{Confirm, Input, Select};
use serde::{Deserialize, Serialize};

const CONFIG_DIR: &str = "lct";
const CONFIG_FILE: &str = "config.toml";
const SERVICE_NAME: &str = "lct.service";
const OVERLAY_DESKTOP_FILE: &str = "lct-overlay.desktop";
const OVERLAY_PID_FILE: &str = "overlay.pid";
const MAX_DAILY_MINUTES: u64 = 24 * 60;

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
struct Config {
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
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct TimeConfig {
    daily_hours: u64,
    daily_minutes: u64,
}

impl Default for TimeConfig {
    fn default() -> Self {
        Self {
            daily_hours: 5,
            daily_minutes: 0,
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ResetConfig {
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
    enabled: bool,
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
    enabled: bool,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct LockConfig {
    grace_seconds: u64,
}

impl Default for LockConfig {
    fn default() -> Self {
        Self { grace_seconds: 30 }
    }
}

fn main() -> Result<()> {
    println!("Limit Computer Time - Configuration");
    println!("==================================\n");

    let mut cfg = load_config();

    loop {
        let options = vec![
            "Set daily time budget",
            "Set overlay position",
            "Enable/disable overlay",
            "Enable/disable audio cues",
            "Test audio now",
            "Test lock now",
            "Set expired unlock grace period",
            "Enable/disable autostart service",
            "Start service now",
            "Stop service now",
            "Exit",
        ];

        let selection = Select::new()
            .with_prompt("Choose an option")
            .items(&options)
            .default(0)
            .interact()?;

        match selection {
            0 => set_daily_budget(&mut cfg)?,
            1 => set_overlay_position(&mut cfg)?,
            2 => toggle_overlay(&mut cfg)?,
            3 => toggle_audio(&mut cfg)?,
            4 => test_audio()?,
            5 => test_lock()?,
            6 => set_grace_period(&mut cfg)?,
            7 => toggle_autostart()?,
            8 => start_service()?,
            9 => stop_service()?,
            10 => {
                println!("Goodbye!");
                break;
            }
            _ => {}
        }

        println!();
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

fn test_audio() -> Result<()> {
    println!("Testing speech...");
    if run_audio_command("espeak-ng", &["Limit Computer Time audio test"])
        || run_audio_command("spd-say", &["Limit Computer Time audio test"])
    {
        println!("Speech test command started.");
    } else {
        println!("Speech test failed. Install espeak-ng or speech-dispatcher.");
    }

    println!("Testing alarm...");
    if run_audio_command("canberra-gtk-play", &["-i", "alarm-clock-elapsed"]) {
        println!("Alarm test command started.");
    } else {
        println!("Alarm test failed. Install libcanberra.");
    }

    Ok(())
}

fn test_lock() -> Result<()> {
    if !Confirm::new()
        .with_prompt("Lock the screen now?")
        .default(false)
        .interact()?
    {
        return Ok(());
    }

    if lock_screen_now() {
        println!("Lock command sent.");
    } else {
        println!("Lock command failed. Tried qdbus6, qdbus, and loginctl.");
    }

    Ok(())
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

fn overlay_pid_path() -> PathBuf {
    config_dir().join(OVERLAY_PID_FILE)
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
    run_systemctl(&["stop", SERVICE_NAME])?;
    println!("Service stopped.");
    Ok(())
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
