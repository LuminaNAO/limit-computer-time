use std::process::exit;

use anyhow::{bail, Result};
use browser_gate::Gate;
use lct_common::config::Config;
use lct_common::desktop::find_binary;
use lct_common::password::{self, TerminalPrompt};
use lct_common::paths::Paths;

const USAGE: &str = "\
browser-gate: pause/resume browsers for a restricted account

  browser-gate status             show current state
  browser-gate off                pause until resumed
  browser-gate off 45             pause for 45 minutes, then resume
  browser-gate off --keep         pause but leave open browsers running
  browser-gate on                 resume
  browser-gate toggle             pause if running, resume if paused
  browser-gate test               preview the notice shown on click

Aliases: disable|deny = off, enable|allow = on
--browser NAME (repeatable) picks browsers; default is [browsers].names
from ~/.config/lct/config.toml, or every known browser. Known browsers
(NAME is the .desktop name; closing ends the process shown):
  firefox (firefox), chromium (chromium), google-chrome (chrome),
  brave-browser (brave). Other names are skipped.

When a parent password is set (limit-computer-time-tui --set-password),
'on', 'toggle' and a timed 'off N' while browsers are paused ask for it.
--password PW (or LCT_PASSWORD) supplies it without a prompt.";

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    match run(&argv) {
        Ok(()) => {}
        Err(e) => {
            eprintln!("browser-gate: {e}");
            exit(if e.is::<UsageError>() { 2 } else { 1 });
        }
    }
}

#[derive(Debug)]
struct UsageError(String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (try: browser-gate --help)", self.0)
    }
}

impl std::error::Error for UsageError {}

fn usage_error(msg: impl Into<String>) -> anyhow::Error {
    UsageError(msg.into()).into()
}

fn run(argv: &[String]) -> Result<()> {
    let mut cmd: Option<String> = None;
    let mut minutes: Option<u64> = None;
    let mut keep = false;
    let mut supplied_password: Option<String> = None;
    let mut browsers: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();

    let mut iter = argv.iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--keep" | "-k" => keep = true,
            "--password" => match iter.next() {
                Some(v) => supplied_password = Some(v.clone()),
                None => return Err(usage_error("--password needs a value")),
            },
            a if a.starts_with("--password=") => {
                supplied_password = Some(a["--password=".len()..].to_string());
            }
            "--browser" => match iter.next() {
                Some(v) => browsers.push(v.clone()),
                None => return Err(usage_error("--browser needs a name")),
            },
            "-h" | "--help" | "help" => {
                println!("{USAGE}");
                return Ok(());
            }
            a if cmd.is_none() && !a.starts_with('-') => cmd = Some(a.to_string()),
            a if matches!(cmd.as_deref(), Some("off" | "disable" | "deny"))
                && minutes.is_none()
                && !a.is_empty()
                && a.chars().all(|c| c.is_ascii_digit()) =>
            {
                minutes = Some(a.parse().map_err(|_| usage_error("minutes out of range"))?);
            }
            a => rest.push(a.to_string()),
        }
    }

    let cmd = cmd.unwrap_or_else(|| "status".to_string());
    let names = if browsers.is_empty() {
        configured_browsers()
    } else {
        browsers
    };
    let bin = find_binary("browser-gate");
    let gate = Gate::new()?;

    if loosens(&cmd, minutes, || gate.status(&names).is_locked()) {
        password::authorize(
            &password::path()?,
            supplied_password.as_deref(),
            &mut TerminalPrompt,
        )?;
    }

    match cmd.as_str() {
        "status" => print_status(&gate, &names),
        "off" | "disable" | "deny" => {
            if let Some(bad) = rest.first() {
                return Err(usage_error(format!(
                    "bad argument: {bad} (use: off [minutes] [--keep])"
                )));
            }
            let s = gate.pause(&names, minutes, keep, &bin)?;
            println!("{}", s.summary());
            println!("  paused: {}", s.blocked.join(" "));
        }
        "on" | "enable" | "allow" => {
            gate.resume(&names)?;
            println!("Browsers enabled.");
        }
        "toggle" => {
            let s = gate.toggle(&names, &bin)?;
            println!("{}", s.summary());
        }
        "test" => gate.clicked("firefox", &[])?,
        // Internal: run by the guard script with the browser name first.
        "_clicked" => {
            let Some((which, args)) = rest.split_first() else {
                bail!("_clicked: missing browser name");
            };
            gate.clicked(which, args)?;
        }
        // Internal: run by the detached auto-resume sleeper.
        "_tick" => gate.tick(&names, &bin)?,
        other => return Err(usage_error(format!("unknown command: {other}"))),
    }

    Ok(())
}

/// Commands that can give browsers back: resuming, toggling, and a timed
/// pause while browsers are already paused (it would replace a longer or
/// open-ended pause). Pausing without a time limit only ever tightens.
fn loosens(cmd: &str, minutes: Option<u64>, paused_now: impl FnOnce() -> bool) -> bool {
    match cmd {
        "on" | "enable" | "allow" | "toggle" => true,
        "off" | "disable" | "deny" => minutes.is_some() && paused_now(),
        _ => false,
    }
}

/// `[browsers].names` from the LCT config, so `browser-gate on` resumes the
/// same set the TUI and the daemon pause.
fn configured_browsers() -> Vec<String> {
    let names = Paths::new()
        .map(|paths| Config::load(&paths.config).browsers.names)
        .unwrap_or_default();
    if names.is_empty() {
        lct_common::config::default_browser_names()
    } else {
        names
    }
}

fn print_status(gate: &Gate, names: &[String]) {
    let s = gate.status(names);
    let or_none = |list: &[String], none: &str| {
        if list.is_empty() {
            none.to_string()
        } else {
            list.join(" ")
        }
    };
    println!("browser-gate status");
    println!("  state      : {}", s.state.as_str());
    println!("  paused     : {}", or_none(&s.blocked, "none"));
    println!("  browsers   : {}", or_none(&s.installed, "none installed"));
    if s.is_locked() {
        match (&s.minutes_left, &s.wake_at) {
            (Some(m), Some(w)) => println!("  auto-resume: in {m} min (at {w})"),
            _ => println!("  auto-resume: never (until 'browser-gate on')"),
        }
    }
    println!("  launchers  : {}", gate.paths.apps.display());
    println!("  log        : {}", gate.paths.log.display());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loosening_commands_are_recognised() {
        for cmd in ["on", "enable", "allow", "toggle"] {
            assert!(loosens(cmd, None, || false), "{cmd}");
        }
        assert!(!loosens("off", None, || true));
        assert!(!loosens("off", Some(30), || false));
        assert!(loosens("off", Some(30), || true));
        assert!(loosens("deny", Some(1), || true));
        for cmd in ["status", "test", "_clicked", "_tick"] {
            assert!(!loosens(cmd, None, || true), "{cmd}");
        }
    }
}
