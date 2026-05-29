use std::fs;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{Context, Result};
use dialoguer::{Input, Select};
use serde::{Deserialize, Serialize};

const CONFIG_DIR: &str = "limit-computer-time";
const CONFIG_FILE: &str = "config.toml";

#[derive(Debug, Serialize, Deserialize, Clone)]
struct Config {
    mode: String,
    duration_minutes: u64,
    position: String,
    autostart_enabled: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: "countdown".into(),
            duration_minutes: 60,
            position: "top-right".into(),
            autostart_enabled: false,
        }
    }
}

fn config_dir() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".config")
        .join(CONFIG_DIR)
}

fn config_path() -> PathBuf {
    config_dir().join(CONFIG_FILE)
}

fn load_config() -> Config {
    match fs::read_to_string(config_path()) {
        Ok(content) => match toml::from_str::<Config>(&content) {
            Ok(cfg) => cfg,
            Err(e) => {
                eprintln!("Warning: failed to parse config: {e}. Using defaults.");
                Config::default()
            }
        },
        Err(_) => Config::default(),
    }
}

fn save_config(cfg: &Config) -> Result<()> {
    let dir = config_dir();
    fs::create_dir_all(&dir).context("Failed to create config directory")?;
    let content =
        toml::to_string_pretty(cfg).context("Failed to serialize config")?;
    fs::write(config_path(), content).context("Failed to write config file")?;
    Ok(())
}

fn find_timer_overlay_path() -> String {
    // Prefer project-local binary if it exists
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(|p| p.join("target").join("debug").join("timer-overlay"));

    if let Some(ref p) = base {
        if p.exists() {
            return p.to_string_lossy().into_owned();
        }
    }

    // Fallback: rely on PATH
    "timer-overlay".into()
}

fn main() -> Result<()> {
    println!("Limit Computer Time - Configuration");
    println!("==================================\n");

    let mut cfg = load_config();

    loop {
        let options = vec![
            "Set timer mode",
            "Set duration (minutes)",
            "Set overlay position",
            "Enable/disable autostart",
            "Test timer now",
            "Exit",
        ];

        let selection = Select::new()
            .with_prompt("Choose an option")
            .items(&options)
            .default(0)
            .interact()?;

        match selection {
            0 => {
                // Set timer mode
                println!("\nCurrent mode: {}", cfg.mode);
                let modes = vec!["countdown", "elapsed"];
                let idx = Select::new()
                    .with_prompt("Select mode")
                    .items(&modes)
                    .default(if cfg.mode == "countdown" { 0 } else { 1 })
                    .interact()?;
                cfg.mode = modes[idx].to_string();
                save_config(&cfg)?;
                println!("Mode set to: {}", cfg.mode);
            }
            1 => {
                // Set duration (minutes)
                println!("\nCurrent duration: {} minutes", cfg.duration_minutes);
                let input: u64 = Input::new()
                    .with_prompt("Enter duration in minutes")
                    .default(cfg.duration_minutes)
                    .interact_text()?;
                cfg.duration_minutes = input;
                save_config(&cfg)?;
                println!("Duration set to: {} minutes", cfg.duration_minutes);
            }
            2 => {
                // Set overlay position
                println!("\nCurrent position: {}", cfg.position);
                let positions = vec![
                    "top-right",
                    "top-left",
                    "bottom-right",
                    "bottom-left",
                ];
                let default_idx = positions
                    .iter()
                    .position(|p| *p == cfg.position)
                    .unwrap_or(0);
                let idx = Select::new()
                    .with_prompt("Select position")
                    .items(&positions)
                    .default(default_idx)
                    .interact()?;
                cfg.position = positions[idx].to_string();
                save_config(&cfg)?;
                println!("Position set to: {}", cfg.position);
            }
            3 => {
                // Enable/disable autostart
                if cfg.autostart_enabled {
                    println!("\nAutostart is currently ENABLED.");
                    let confirm = dialoguer::Confirm::new()
                        .with_prompt("Disable autostart?")
                        .default(false)
                        .interact()?;
                    if confirm {
                        remove_autostart()?;
                        cfg.autostart_enabled = false;
                        save_config(&cfg)?;
                        println!("Autostart disabled.");
                    }
                } else {
                    println!("\nAutostart is currently DISABLED.");
                    let confirm = dialoguer::Confirm::new()
                        .with_prompt("Enable autostart?")
                        .default(true)
                        .interact()?;
                    if confirm {
                        match install_autostart(&cfg) {
                            Ok(()) => {
                                cfg.autostart_enabled = true;
                                save_config(&cfg)?;
                                println!("Autostart enabled.");
                            }
                            Err(e) => {
                                eprintln!("Failed to enable autostart: {e}");
                            }
                        }
                    }
                }
            }
            4 => {
                // Test timer now (1 minute)
                println!("\nStarting a test timer for 1 minute...");
                let bin = find_timer_overlay_path();
                let duration_secs = 60u64;

                let status = Command::new(&bin)
                    .arg("--mode")
                    .arg(&cfg.mode)
                    .arg("--duration")
                    .arg(duration_secs.to_string())
                    .arg("--position")
                    .arg(&cfg.position)
                    .status()
                    .unwrap_or_else(|e| {
                        eprintln!("Failed to start timer-overlay: {e}");
                        std::process::exit(1);
                    });

                if !status.success() {
                    eprintln!(
                        "timer-overlay exited with code: {:?}",
                        status.code()
                    );
                }
            }
            5 => {
                println!("Goodbye!");
                break;
            }
            _ => {}
        }

        println!();
    }

    Ok(())
}

fn systemd_user_dir() -> PathBuf {
    config_dir()
        .parent()
        .unwrap()
        .join("systemd")
        .join("user")
}

fn autostart_dir() -> PathBuf {
    config_dir()
        .parent()
        .unwrap()
        .join("autostart")
}

fn install_autostart(cfg: &Config) -> Result<()> {
    let duration_secs = cfg.duration_minutes * 60;
    let bin = find_timer_overlay_path();

    // Prefer systemd user service if directory exists
    if systemd_user_dir().exists() {
        fs::create_dir_all(systemd_user_dir())?;

        let service_content = format!(
            r#"[Unit]
Description=Limit Computer Time - Timer Overlay
After=graphical-session.target

[Service]
ExecStart={bin} --mode {mode} --duration {duration} --position {pos}
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
"#,
            bin = bin,
            mode = cfg.mode,
            duration = duration_secs,
            pos = cfg.position,
        );

        let service_path = systemd_user_dir()
            .join("limit-computer-time.service");
        fs::write(&service_path, service_content)?;

        // Try to enable the service (non-critical)
        let _ = Command::new("systemctl")
            .args(&["--user", "daemon-reload"])
            .status();
        let _ = Command::new("systemctl")
            .args(&["--user", "enable", "--now", "limit-computer-time.service"])
            .status();

        return Ok(());
    }

    // Fallback: XDG autostart desktop entry
    fs::create_dir_all(autostart_dir())?;

    let desktop_content = format!(
        r#"[Desktop Entry]
Type=Application
Name=Limit Computer Time
Comment=Timer overlay that locks the screen when time expires
Exec={bin} --mode {mode} --duration {duration} --position {pos}
Hidden=false
NoDisplay=false
X-GNOME-Autostart-enabled=true
"#,
        bin = bin,
        mode = cfg.mode,
        duration = duration_secs,
        pos = cfg.position,
    );

    let desktop_path = autostart_dir().join("limit-computer-time.desktop");
    fs::write(desktop_path, desktop_content)?;
    Ok(())
}

fn remove_autostart() -> Result<()> {
    // Remove systemd user service if present
    let service_path = systemd_user_dir()
        .join("limit-computer-time.service");
    if service_path.exists() {
        let _ = Command::new("systemctl")
            .args(&["--user", "disable", "--now", "limit-computer-time.service"])
            .status();
        let _ = Command::new("systemctl")
            .args(&["--user", "daemon-reload"])
            .status();
        fs::remove_file(service_path).ok();
    }

    // Remove desktop autostart if present
    let desktop_path = autostart_dir().join("limit-computer-time.desktop");
    if desktop_path.exists() {
        fs::remove_file(desktop_path).ok();
    }

    Ok(())
}
