use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result};
use dialoguer::{Confirm, Input, Select};
use serde::{Deserialize, Serialize};

const CONFIG_DIR: &str = "lct";
const CONFIG_FILE: &str = "config.toml";
const SERVICE_NAME: &str = "lct.service";
const OVERLAY_DESKTOP_FILE: &str = "lct-overlay.desktop";
const OVERLAY_PID_FILE: &str = "overlay.pid";
const LCT_LOCKSCREEN_PACKAGE: &str = "org.lct.lockscreen.desktop";
const LCT_LOCKSCREEN_NAME: &str = "Limit Computer Time Lock Screen";
const PREVIOUS_LOCKSCREEN_PACKAGE_FILE: &str = "previous-lockscreen-package";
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

    loop {
        let mut cfg = load_config();
        print_current_settings(&cfg);

        let options = vec![
            "Set daily time budget",
            "Set overlay position",
            "Enable/disable overlay",
            "Enable/disable audio cues",
            "Test time alert now",
            "Test alarm now",
            "Test lock now",
            "Install/update lock screen timer",
            "Remove lock screen timer",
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
            4 => test_time_alert()?,
            5 => test_alarm()?,
            6 => test_lock()?,
            7 => install_lock_screen_timer()?,
            8 => remove_lock_screen_timer()?,
            9 => set_grace_period(&mut cfg)?,
            10 => toggle_autostart()?,
            11 => start_service()?,
            12 => stop_service()?,
            13 => {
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
    println!("Current settings:");
    println!(
        "  Daily budget: {}h {}m",
        cfg.time.daily_hours, cfg.time.daily_minutes
    );
    println!(
        "  Overlay: {} ({})",
        enabled_label(cfg.overlay.enabled),
        cfg.overlay.position
    );
    println!("  Audio cues: {}", enabled_label(cfg.audio.enabled));
    println!("  Expired unlock grace: {}s", cfg.lock.grace_seconds);
    println!(
        "  Autostart service: {}",
        installed_label(service_path().exists())
    );
    println!(
        "  Lock screen timer: {}",
        installed_label(lockscreen_package_dir().exists())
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
    let previous_package =
        active_non_lct_look_and_feel_package().or_else(read_previous_lockscreen_package);
    let source_package = find_source_look_and_feel_package()
        .context("Could not find an installed Plasma look-and-feel package to extend")?;
    let target_package = lockscreen_package_dir();

    if target_package.exists() {
        fs::remove_dir_all(&target_package).with_context(|| {
            format!(
                "Failed to remove old lock screen package at {}",
                target_package.display()
            )
        })?;
    }

    copy_dir_all(&source_package, &target_package).with_context(|| {
        format!(
            "Failed to copy Plasma look-and-feel package from {}",
            source_package.display()
        )
    })?;

    let lockscreen_dir = target_package.join("contents").join("lockscreen");
    if !lockscreen_dir.exists() {
        let fallback = plasma_shell_lockscreen_dir();
        copy_dir_all(&fallback, &lockscreen_dir).with_context(|| {
            format!(
                "Failed to copy Plasma shell lock screen files from {}",
                fallback.display()
            )
        })?;
    }

    write_lock_screen_manifest(&target_package)?;
    write_lct_timer_qml(&lockscreen_dir)?;
    inject_lct_timer(&lockscreen_dir.join("LockScreenUi.qml"))?;

    if let Some(previous_package) = previous_package {
        write_previous_lockscreen_package(&previous_package)?;
    }

    println!(
        "Installed lock screen timer package at {}.",
        target_package.display()
    );

    if run_apply_look_and_feel(LCT_LOCKSCREEN_PACKAGE) {
        println!("Applied Plasma look-and-feel package: {LCT_LOCKSCREEN_PACKAGE}");
    } else {
        println!(
            "Package installed, but applying it failed. Select \"{LCT_LOCKSCREEN_NAME}\" in KDE System Settings > Appearance > Global Theme."
        );
    }

    Ok(())
}

fn remove_lock_screen_timer() -> Result<()> {
    let target_package = lockscreen_package_dir();
    if target_package.exists() {
        fs::remove_dir_all(&target_package).with_context(|| {
            format!(
                "Failed to remove lock screen package at {}",
                target_package.display()
            )
        })?;
        println!("Removed lock screen timer package.");
    } else {
        println!("Lock screen timer package is not installed.");
    }

    if let Some(previous_package) = read_previous_lockscreen_package() {
        if run_apply_look_and_feel(&previous_package) {
            println!("Restored previous Plasma look-and-feel package: {previous_package}");
            let _ = fs::remove_file(previous_lockscreen_package_path());
            return Ok(());
        }
    }

    println!("If it was active, select your previous Global Theme in KDE System Settings to switch back.");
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

fn previous_lockscreen_package_path() -> PathBuf {
    config_dir().join(PREVIOUS_LOCKSCREEN_PACKAGE_FILE)
}

fn plasma_user_look_and_feel_dir() -> PathBuf {
    home_dir()
        .join(".local")
        .join("share")
        .join("plasma")
        .join("look-and-feel")
}

fn lockscreen_package_dir() -> PathBuf {
    plasma_user_look_and_feel_dir().join(LCT_LOCKSCREEN_PACKAGE)
}

fn plasma_shell_lockscreen_dir() -> PathBuf {
    PathBuf::from("/usr/share/plasma/shells/org.kde.plasma.desktop/contents/lockscreen")
}

fn find_source_look_and_feel_package() -> Option<PathBuf> {
    if let Some(package) = read_previous_lockscreen_package() {
        if let Some(path) = find_look_and_feel_package(&package) {
            return Some(path);
        }
    }

    for package in active_look_and_feel_candidates() {
        if package == LCT_LOCKSCREEN_PACKAGE {
            continue;
        }
        if let Some(path) = find_look_and_feel_package(&package) {
            return Some(path);
        }
    }

    for package in ["CachyOS-Nord", "org.kde.breeze.desktop"] {
        if let Some(path) = find_look_and_feel_package(package) {
            return Some(path);
        }
    }

    None
}

fn active_non_lct_look_and_feel_package() -> Option<String> {
    active_look_and_feel_candidates()
        .into_iter()
        .find(|package| package != LCT_LOCKSCREEN_PACKAGE)
}

fn read_previous_lockscreen_package() -> Option<String> {
    fs::read_to_string(previous_lockscreen_package_path())
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != LCT_LOCKSCREEN_PACKAGE)
}

fn write_previous_lockscreen_package(package: &str) -> Result<()> {
    fs::create_dir_all(config_dir()).context("Failed to create config directory")?;
    fs::write(previous_lockscreen_package_path(), package)
        .context("Failed to save previous Plasma look-and-feel package")
}

fn active_look_and_feel_candidates() -> Vec<String> {
    let mut packages = Vec::new();

    if let Ok(output) = Command::new("kreadconfig6")
        .args([
            "--file",
            "kdeglobals",
            "--group",
            "KDE",
            "--key",
            "LookAndFeelPackage",
        ])
        .output()
    {
        let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !value.is_empty() {
            packages.push(value);
        }
    }

    let kdeglobals = home_dir().join(".config").join("kdeglobals");
    if let Ok(content) = fs::read_to_string(kdeglobals) {
        if let Some(value) = read_ini_value(&content, "KDE", "LookAndFeelPackage") {
            if !packages.contains(&value) {
                packages.push(value);
            }
        }
    }

    packages
}

fn read_ini_value(content: &str, group: &str, key: &str) -> Option<String> {
    let mut in_group = false;

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_group = &trimmed[1..trimmed.len() - 1] == group;
            continue;
        }

        if !in_group {
            continue;
        }

        let Some((line_key, value)) = trimmed.split_once('=') else {
            continue;
        };

        if line_key.trim() == key {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }

    None
}

fn find_look_and_feel_package(package: &str) -> Option<PathBuf> {
    [
        plasma_user_look_and_feel_dir(),
        PathBuf::from("/usr/share/plasma/look-and-feel"),
        PathBuf::from("/usr/share/plasma/lookandfeel"),
    ]
    .into_iter()
    .map(|dir| dir.join(package))
    .find(|path| path.join("metadata.json").exists())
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

fn write_lock_screen_manifest(package_dir: &Path) -> Result<()> {
    let manifest = format!(
        r#"{{
    "KPackageStructure": "Plasma/LookAndFeel",
    "KPlugin": {{
        "Authors": [
            {{
                "Name": "Limit Computer Time"
            }}
        ],
        "Category": "Global Themes (Plasma 6)",
        "Description": "Current Plasma look-and-feel with the Limit Computer Time lock screen timer",
        "EnabledByDefault": false,
        "Id": "{LCT_LOCKSCREEN_PACKAGE}",
        "License": "AGPL-3.0-or-later",
        "Name": "{LCT_LOCKSCREEN_NAME}",
        "ServiceTypes": [
            "Plasma/LookAndFeel"
        ],
        "Version": "0.1.0",
        "Website": "https://www.gnu.org/licenses/agpl-3.0.html"
    }},
    "X-KPackage-Dependencies": []
}}
"#
    );

    fs::write(package_dir.join("metadata.json"), &manifest)
        .context("Failed to write lock screen package metadata")?;
    fs::write(package_dir.join("manifest.json"), manifest)
        .context("Failed to write lock screen package manifest")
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
    property string mainText: ""
    property string subText: ""

    implicitWidth: timerColumn.implicitWidth
    implicitHeight: timerColumn.implicitHeight
    visible: mainText.length > 0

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
                mainText = "";
                subText = "";
                return;
            }}

            const state = JSON.parse(xhr.responseText);
            if (state.expired) {{
                mainText = "TIME EXPIRED";
                subText = state.message || "locked until reset";
            }} else {{
                mainText = formatDuration(state.remaining_seconds);
                subText = state.locked ? "paused while locked" : (state.message || "remaining");
            }}
        }} catch (error) {{
            mainText = "";
            subText = "";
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
        running: true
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

fn run_apply_look_and_feel(package: &str) -> bool {
    if Command::new("plasma-apply-lookandfeel")
        .args(["--apply", package])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
    {
        return true;
    }

    Command::new("lookandfeeltool")
        .args(["-a", package])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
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
