use std::process::exit;

use anyhow::Result;
use browser_gate::{names_or_default, resolve_bin, Gate};

fn usage() -> &'static str {
    "browser-gate — pause/resume browsers for a restricted account\n\n\
     browser-gate status             show current state\n\
     browser-gate off                pause until resumed\n\
     browser-gate off 45             pause for 45 minutes, auto-resume\n\
     browser-gate off --keep         pause but leave open browsers running\n\
     browser-gate on                 resume\n\
     browser-gate toggle             flip the other way\n\
     browser-gate test               preview the popup shown on click\n\n\
     Accepted aliases: disable|deny / enable|allow\n\
     Browser list: --browser NAME (repeatable), default firefox chromium"
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&argv) {
        eprintln!("browser-gate: {e}");
        exit(1);
    }
}

fn run(argv: &[String]) -> Result<()> {
    let mut cmd: Option<String> = None;
    let mut minutes: Option<u64> = None;
    let mut keep = false;
    let mut browsers: Vec<String> = Vec::new();
    let mut rest: Vec<String> = Vec::new();

    let mut iter = argv.iter().peekable();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--keep" | "-k" => keep = true,
            "--browser" => {
                if let Some(v) = iter.next() {
                    browsers.push(v.clone());
                }
            }
            "-h" | "--help" | "help" => {
                println!("{}", usage());
                return Ok(());
            }
            a if cmd.is_none() && !a.starts_with('-') => cmd = Some(a.to_string()),
            a if cmd.as_deref() == Some("off") && a.chars().all(|c| c.is_ascii_digit()) => {
                minutes = Some(a.parse()?);
            }
            a => rest.push(a.to_string()),
        }
    }

    let cmd = cmd.unwrap_or_else(|| "status".to_string());
    let names = names_or_default(if browsers.is_empty() { None } else { Some(browsers) });
    let bin = resolve_bin();
    let gate = Gate::new()?;

    match cmd.as_str() {
        "status" => {
            let s = gate.status(&names);
            println!("browser-gate status");
            println!("  state      : {}", s.state.as_str());
            println!(
                "  blocked    : {}",
                if s.blocked.is_empty() {
                    "none".to_string()
                } else {
                    s.blocked.join(" ")
                }
            );
            println!(
                "  browsers   : {}",
                if s.installed.is_empty() {
                    "none installed".to_string()
                } else {
                    s.installed.join(" ")
                }
            );
            if s.is_locked() {
                match (&s.minutes_left, &s.wake_at) {
                    (Some(m), Some(w)) => println!("  auto-wake  : in {m} min (at {w})"),
                    _ => println!("  auto-wake  : never (until 'browser-gate on')"),
                }
            }
            println!("  launcher   : {}", gate.paths.apps.display());
            println!("  log        : {}", gate.paths.log.display());
        }
        "off" | "disable" | "deny" => {
            if !rest.is_empty() {
                eprintln!("bad argument: {}  (use: off [minutes] [--keep])", rest[0]);
                exit(2);
            }
            let s = gate.pause(&names, minutes, keep, &bin)?;
            println!("{}", s.summary());
            println!("  locked: {}", s.blocked.join(" "));
            println!("  games and everything else are untouched.");
        }
        "on" | "enable" | "allow" => {
            let s = gate.resume(&names)?;
            println!("Browsers ON — all normal.");
            let _ = s;
        }
        "toggle" => {
            let s = gate.toggle(&names, &bin)?;
            println!("{}", s.summary());
        }
        "restart" => {
            gate.pause(&names, None, false, &bin)?;
            gate.resume(&names)?;
            println!("Browsers restarted — all normal.");
        }
        "test" => {
            gate.clicked("firefox", &[])?;
        }
        "_clicked" => {
            // Called by the guard: argv[0] of rest is the program name.
            let which = rest.first().cloned().unwrap_or_default();
            if which.is_empty() {
                eprintln!("browser-gate _clicked: missing program name");
                exit(2);
            }
            gate.clicked(&which, &rest[1..])?;
        }
        "_tick" => {
            gate.tick(&names, &bin)?;
        }
        other => {
            eprintln!("unknown: {other}  (try: browser-gate --help)");
            exit(2);
        }
    }

    Ok(())
}
