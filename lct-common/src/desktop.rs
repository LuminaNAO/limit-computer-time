//! Desktop side effects shared by the daemon and the TUI: screen lock, lock
//! detection, alarm sound, speech, and finding sibling binaries.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SCREENSAVER: [&str; 2] = ["org.freedesktop.ScreenSaver", "/ScreenSaver"];

fn quiet(program: &str) -> Command {
    let mut command = Command::new(program);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn succeeds(command: &mut Command) -> bool {
    command.status().map(|s| s.success()).unwrap_or(false)
}

fn spawns(command: &mut Command) -> bool {
    command.spawn().is_ok()
}

/// Lock the session through KDE's ScreenSaver D-Bus interface, falling back
/// to `loginctl lock-session`. Returns false when every method failed.
pub fn lock_screen() -> bool {
    for program in ["qdbus6", "qdbus"] {
        if succeeds(
            quiet(program)
                .args(SCREENSAVER)
                .arg("org.freedesktop.ScreenSaver.Lock"),
        ) {
            return true;
        }
    }
    succeeds(quiet("loginctl").arg("lock-session"))
}

pub fn is_screen_locked() -> bool {
    for program in ["qdbus6", "qdbus"] {
        let output = Command::new(program)
            .args(SCREENSAVER)
            .arg("org.freedesktop.ScreenSaver.GetActive")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(output) = output {
            if output.status.success() {
                return String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .eq_ignore_ascii_case("true");
            }
        }
    }

    if let Ok(session_id) = std::env::var("XDG_SESSION_ID") {
        let output = Command::new("loginctl")
            .args(["show-session", &session_id, "-p", "LockedHint", "--value"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output();
        if let Ok(output) = output {
            if output.status.success() {
                let value = String::from_utf8_lossy(&output.stdout);
                let value = value.trim();
                return value.eq_ignore_ascii_case("yes") || value.eq_ignore_ascii_case("true");
            }
        }
    }

    false
}

/// Start an alarm sound: KDE/freedesktop sound files through `pw-play` or
/// `paplay`, then `canberra-gtk-play` sound events. Returns false when
/// nothing could be started.
pub fn play_alarm() -> bool {
    const FILES: [&str; 3] = [
        "/usr/share/sounds/ocean/stereo/alarm-clock-elapsed.oga",
        "/usr/share/sounds/freedesktop/stereo/alarm-clock-elapsed.oga",
        "/usr/share/sounds/freedesktop/stereo/dialog-warning.oga",
    ];
    const EVENTS: [&str; 3] = ["alarm-clock-elapsed", "dialog-warning", "bell"];

    FILES.iter().any(|file| play_sound_file(file))
        || EVENTS
            .iter()
            .any(|event| spawns(quiet("canberra-gtk-play").args(["-i", event])))
}

fn play_sound_file(path: &str) -> bool {
    Path::new(path).exists()
        && ["pw-play", "paplay"]
            .iter()
            .any(|player| spawns(quiet(player).arg(path)))
}

/// Speak `text` with `espeak-ng`, falling back to `spd-say`.
pub fn speak(text: &str) -> bool {
    spawns(quiet("espeak-ng").arg(text)) || spawns(quiet("spd-say").arg(text))
}

/// Path of a sibling binary next to the running executable, or the bare name
/// (resolved through `PATH`) when there is none.
pub fn find_binary(name: &str) -> String {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(name)))
        .filter(|sibling| sibling.exists())
        .map(|sibling| sibling.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string())
}

/// First match for `program` on `PATH`.
pub fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
}
