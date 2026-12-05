use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use dialoguer::{Confirm, FuzzySelect, Input, Select};

use lct_common::config::{parse_hhmm, BrowserConfig, Config, MAX_DAILY_MINUTES};
use lct_common::desktop::{find_binary, lock_screen, play_alarm, speak, which};
use lct_common::password::{self, Authorized, TerminalPrompt};
use lct_common::paths::Paths;
use lct_common::request::{self, RequestKind, RequestOutcome};
use lct_common::state::{format_hms, state_is_stale, State};
use lct_common::youtube::{self, PolicyPaths};

const SERVICE_NAME: &str = "lct.service";
const OVERLAY_DESKTOP_FILE: &str = "lct-overlay.desktop";
const PLASMA_DESKTOP_SHELL_PACKAGE: &str = "org.kde.plasma.desktop";
const LEGACY_LCT_LOCKSCREEN_PACKAGE: &str = "org.lct.lockscreen.desktop";
const QML_XHR_ENV_FILE: &str = "lct.conf";

const USAGE: &str = "\
limit-computer-time-tui: configure Limit Computer Time

  limit-computer-time-tui                     open the menu
  limit-computer-time-tui --set-password      set or change the parent password
  limit-computer-time-tui --unset-password    remove the parent password
  limit-computer-time-tui --block-youtube     block YouTube in Firefox/Chromium/Chrome (needs sudo)
  limit-computer-time-tui --unblock-youtube   remove that block (needs sudo and the password)
  limit-computer-time-tui --youtube-status    show whether YouTube is blocked
  limit-computer-time-tui --status            time left today, break, browsers
  limit-computer-time-tui --break MINUTES     have a break now
  limit-computer-time-tui --cancel-break      end the running break, start a fresh stint (password)
  limit-computer-time-tui --add-minutes N     add N minutes to today only (password)
  limit-computer-time-tui --reset-today       today's used time back to 0 (password)
  limit-computer-time-tui --version

Options:
  --password PW       the current password, for scripts (or set LCT_PASSWORD)
  --new-password PW   the new password for --set-password (or set LCT_NEW_PASSWORD)
  --json              machine-readable output for --status and the daemon
                      commands (--break, --cancel-break, --add-minutes,
                      --reset-today)

Without --password a terminal prompt asks for it, with input hidden.
--break, --cancel-break, --add-minutes and --reset-today are applied by the
running lct daemon. Exit code 0: done; 2: the daemon declined (for example no break is
running); 1: error, wrong password, or the daemon is not running.";

/// Exit code when the daemon answered but declined the request.
const EXIT_DECLINED: i32 = 2;

static PATHS: OnceLock<Paths> = OnceLock::new();

fn paths() -> &'static Paths {
    PATHS.get().expect("paths are set at start-up")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cmd {
    Menu,
    SetPassword,
    UnsetPassword,
    BlockYoutube,
    UnblockYoutube,
    YoutubeStatus,
    Status,
    /// A request applied by the daemon (cancel break, add minutes, reset).
    Daemon(RequestKind),
    Help,
    Version,
}

#[derive(Debug, PartialEq, Eq)]
struct Cli {
    command: Cmd,
    password: Option<String>,
    new_password: Option<String>,
    json: bool,
}

fn parse_cli(args: &[String]) -> Result<Cli> {
    let mut cli = Cli {
        command: Cmd::Menu,
        password: None,
        new_password: None,
        json: false,
    };
    let set_command = |cli: &mut Cli, command: Cmd| -> Result<()> {
        if cli.command != Cmd::Menu {
            bail!("give only one command (see --help)");
        }
        cli.command = command;
        Ok(())
    };

    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String> {
            inline
                .clone()
                .or_else(|| iter.next().cloned())
                .with_context(|| format!("{name} needs a value"))
        };
        match flag {
            "--password" => cli.password = Some(value("--password")?),
            "--new-password" => cli.new_password = Some(value("--new-password")?),
            "--set-password" => set_command(&mut cli, Cmd::SetPassword)?,
            "--unset-password" => set_command(&mut cli, Cmd::UnsetPassword)?,
            "--block-youtube" => set_command(&mut cli, Cmd::BlockYoutube)?,
            "--unblock-youtube" => set_command(&mut cli, Cmd::UnblockYoutube)?,
            "--youtube-status" => set_command(&mut cli, Cmd::YoutubeStatus)?,
            "--status" => set_command(&mut cli, Cmd::Status)?,
            "--cancel-break" => set_command(&mut cli, Cmd::Daemon(RequestKind::CancelBreak))?,
            "--reset-today" => set_command(&mut cli, Cmd::Daemon(RequestKind::ResetToday))?,
            "--add-minutes" => {
                let minutes = parse_minutes(&value("--add-minutes")?)?;
                set_command(&mut cli, Cmd::Daemon(RequestKind::AddMinutes { minutes }))?
            }
            "--break" => {
                let minutes = parse_minutes(&value("--break")?)?;
                set_command(&mut cli, Cmd::Daemon(RequestKind::Break { minutes }))?
            }
            "--json" => cli.json = true,
            "-h" | "--help" => set_command(&mut cli, Cmd::Help)?,
            "-V" | "--version" => set_command(&mut cli, Cmd::Version)?,
            other => bail!("unknown argument: {other} (see --help)"),
        }
    }
    if cli.new_password.is_some() && cli.command != Cmd::SetPassword {
        bail!("--new-password only goes with --set-password");
    }
    if cli.json && !matches!(cli.command, Cmd::Status | Cmd::Daemon(_)) {
        bail!("--json only goes with --status and the daemon commands (see --help)");
    }
    Ok(cli)
}

/// Minutes for a break or extra time: a whole number from 1 to 24 hours.
fn parse_minutes(raw: &str) -> Result<u64> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|m| (1..=MAX_DAILY_MINUTES).contains(m))
        .with_context(|| format!("minutes must be a whole number from 1 to {MAX_DAILY_MINUTES}, not {raw:?}"))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("Error: {e:#}");
            std::process::exit(1);
        }
    }
}

/// Runs one command; returns the exit code.
fn run(args: &[String]) -> Result<i32> {
    let cli = parse_cli(args)?;
    match cli.command {
        Cmd::Help => {
            println!("{USAGE}");
            return Ok(0);
        }
        Cmd::Version => {
            println!("limit-computer-time-tui v{}", env!("CARGO_PKG_VERSION"));
            return Ok(0);
        }
        _ => {}
    }

    let _ = PATHS.set(Paths::new()?);
    // Under sudo (needed for the YouTube block) the password is still the
    // invoking user's, not root's.
    let password_file = &password::path()?;
    let supplied = cli.password.as_deref();
    let mut prompt = TerminalPrompt;

    match cli.command {
        Cmd::SetPassword => {
            let had_one = password::is_set(password_file);
            password::set(password_file, supplied, cli.new_password.as_deref(), &mut prompt)?;
            chown_to_invoking_user(password_file);
            println!(
                "Password {} ({}).",
                if had_one { "changed" } else { "set" },
                password_file.display()
            );
        }
        Cmd::UnsetPassword => {
            if password::unset(password_file, supplied, &mut prompt)? {
                println!("Password removed.");
            } else {
                println!("No password is set.");
            }
        }
        Cmd::BlockYoutube => block_youtube()?,
        Cmd::UnblockYoutube => {
            password::authorize(password_file, supplied, &mut prompt)?;
            unblock_youtube()?;
        }
        Cmd::YoutubeStatus => {
            println!("YouTube: {}", youtube::status(&PolicyPaths::system()).as_str());
        }
        Cmd::Status => print_status(cli.json)?,
        Cmd::Daemon(action) => {
            // A break only tightens; everything else needs the password.
            let auth = if action.loosens() {
                Some(password::authorize(password_file, supplied, &mut prompt)?)
            } else {
                None
            };
            let outcome = request::send(paths(), action, auth.as_ref())?;
            if cli.json {
                println!("{}", serde_json::to_string(&outcome)?);
            } else if outcome.applied {
                println!("{}", outcome.message);
            } else {
                eprintln!("{}", outcome.message);
            }
            if !outcome.applied {
                return Ok(EXIT_DECLINED);
            }
        }
        Cmd::Menu => {
            let auth = password::authorize(password_file, supplied, &mut prompt)?;
            menu(auth)?;
        }
        Cmd::Help | Cmd::Version => unreachable!("handled above"),
    }
    Ok(0)
}

/// `--status`: the same line the menu shows, or JSON.
fn print_status(json: bool) -> Result<()> {
    let cfg = load_config();
    let state = State::load(&paths().state);
    let running = state.is_some() && !state_is_stale(&paths().state);
    let browsers = gate_status(&cfg.browsers);
    if json {
        let value = match state.filter(|_| running) {
            Some(st) => serde_json::json!({
                "daemon_running": true,
                "date": st.date,
                "daily_budget_seconds": st.daily_budget_seconds,
                "extra_seconds": st.extra_seconds,
                "used_seconds": st.used_seconds(),
                "remaining_seconds": st.remaining_seconds,
                "expired": st.expired,
                "on_break": st.on_break,
                "break_remaining_seconds": st.break_remaining_seconds,
                "stint_enabled": st.stint_enabled,
                "stint_remaining_seconds": st.stint_remaining_seconds,
                "start_remaining_seconds": st.start_remaining_seconds,
                "locked": st.locked,
                "browsers_paused": browsers.is_locked(),
                "message": st.message,
            }),
            None => serde_json::json!({
                "daemon_running": false,
                "browsers_paused": browsers.is_locked(),
            }),
        };
        println!("{value}");
    } else {
        println!("{}", status_line(state.as_ref(), running, &browsers.summary()));
    }
    Ok(())
}

/// One line: time left today, break or not, browsers paused or not.
fn status_line(state: Option<&State>, running: bool, browsers: &str) -> String {
    let today = match state {
        Some(_) if !running => "daemon not running".to_string(),
        None => "daemon not running".to_string(),
        Some(st) => {
            let mut today = if st.expired {
                "time expired".to_string()
            } else {
                format!("{} left today", format_hms(st.remaining_seconds))
            };
            if st.extra_seconds > 0 {
                today.push_str(&format!(" (incl. {} extra)", format_seconds(st.extra_seconds)));
            }
            if st.on_break {
                today.push_str(&format!(
                    " | on break, {} to go",
                    format_hms(st.break_remaining_seconds)
                ));
            } else if st.start_remaining_seconds > 0 {
                today.push_str(&format!(
                    " | before start time, {} to go",
                    format_hms(st.start_remaining_seconds)
                ));
            } else {
                today.push_str(" | no break");
            }
            today
        }
    };
    format!("Status: {today} | {browsers}")
}

/// A password file written under sudo belongs to root; hand it (and the
/// config directory, if sudo created it) back to the person whose home it is
/// in, so the TUI can read it without sudo.
fn chown_to_invoking_user(path: &Path) {
    if !password::running_as_root() {
        return;
    }
    let ids = |var: &str| std::env::var(var).ok().and_then(|v| v.parse::<u32>().ok());
    if let (Some(uid), Some(gid)) = (ids("SUDO_UID"), ids("SUDO_GID")) {
        for target in [Some(path), path.parent()].into_iter().flatten() {
            let _ = std::os::unix::fs::chown(target, Some(uid), Some(gid));
        }
    }
}

fn block_youtube() -> Result<()> {
    youtube::block(&PolicyPaths::system()).map_err(sudo_hint)?;
    println!("YouTube blocked in Firefox, Chromium and Chrome. Restart open browsers to apply.");
    Ok(())
}

fn unblock_youtube() -> Result<()> {
    youtube::unblock(&PolicyPaths::system()).map_err(sudo_hint)?;
    println!("YouTube unblocked. Restart open browsers to apply.");
    Ok(())
}

/// Turn a permission error on the policy files into a plain instruction. The
/// tool never runs sudo itself.
fn sudo_hint(err: anyhow::Error) -> anyhow::Error {
    if youtube::is_permission_error(&err) {
        anyhow::anyhow!(
            "browser policies live in /etc and need root: run with sudo, e.g. \
             sudo limit-computer-time-tui --block-youtube ({err:#})"
        )
    } else {
        err
    }
}

/// What a menu action works on: the config as it is on disk now, and the
/// proof that the password was given when the menu opened.
struct Session {
    cfg: Config,
    auth: Authorized,
}

type Action = fn(&mut Session) -> Result<()>;

/// One menu entry: an action, or a submenu of actions. Submenus get a "Back"
/// entry and the top level an "Exit" entry when shown.
enum Item {
    Action(&'static str, Action),
    Group(&'static str, &'static [Item]),
}

impl Item {
    fn label(&self) -> &'static str {
        match self {
            Item::Action(label, _) | Item::Group(label, _) => label,
        }
    }
}

const BACK: &str = "Back";
const EXIT: &str = "Exit";

/// The menu, in display order. Labels and handlers live side by side so they
/// cannot drift apart, and this table is the only dispatch.
const MENU: &[Item] = &[
    Item::Action("Have a break now", |_| have_break_now()),
    Item::Action("Cancel break", cancel_break),
    Item::Group(
        "Limits",
        &[
            Item::Action("Set daily time budget", |s| set_daily_budget(&mut s.cfg)),
            Item::Action("Add extra time today", add_extra_time),
            Item::Action("Reset today's usage", reset_today),
            Item::Action("Set earliest start time", |s| set_earliest_start(&mut s.cfg)),
        ],
    ),
    Item::Group(
        "Unlock grace period and maximum stint settings",
        &[
            Item::Action("Set expired unlock grace period", |s| set_grace_period(&mut s.cfg)),
            Item::Action("Enable/disable declining grace", |s| toggle_declining_grace(&mut s.cfg)),
            Item::Action("Set declining grace limits", |s| set_declining_grace_limits(&mut s.cfg)),
            Item::Action("Enable/disable maximum stint mode", |s| toggle_stint(&mut s.cfg)),
            Item::Action("Set maximum stint and minimum break", |s| set_stint_limits(&mut s.cfg)),
        ],
    ),
    Item::Group(
        "Browsers",
        &[
            Item::Action("Pause browsers now", |s| pause_browsers_now(&mut s.cfg)),
            Item::Action("Pause browsers for N minutes", |s| pause_browsers_for(&mut s.cfg)),
            Item::Action("Enable browsers now", |s| enable_browsers_now(&mut s.cfg)),
            Item::Action("Enable/disable browser lock", |s| toggle_browser_lock(&mut s.cfg)),
            Item::Action("Set browser lock behaviour", |s| set_browser_behaviour(&mut s.cfg)),
            Item::Action("Set browser list", |s| set_browser_list(&mut s.cfg)),
            Item::Action("Block/unblock YouTube", |_| toggle_youtube()),
        ],
    ),
    Item::Group(
        "Overlay and sound",
        &[
            Item::Action("Set overlay position", |s| set_overlay_position(&mut s.cfg)),
            Item::Action("Enable/disable overlay", |s| toggle_overlay(&mut s.cfg)),
            Item::Action("Enable/disable audio cues", |s| toggle_audio(&mut s.cfg)),
            Item::Action("Install/update lock screen timer", |_| install_lock_screen_timer()),
            Item::Action("Remove lock screen timer", |_| remove_lock_screen_timer()),
        ],
    ),
    Item::Group(
        "Tests",
        &[
            Item::Action("Test time alert now", |_| test_time_alert()),
            Item::Action("Test alarm now", |_| test_alarm()),
            Item::Action("Test lock now", |_| test_lock()),
        ],
    ),
    Item::Group(
        "Service",
        &[
            Item::Action("Enable/disable autostart service", |_| toggle_autostart()),
            Item::Action("Start service now", |_| start_service()),
            Item::Action("Stop service now", |_| stop_service()),
        ],
    ),
    Item::Group(
        "Password",
        &[
            Item::Action("Set/change password", set_password_from_menu),
            Item::Action("Remove password", |_| unset_password_from_menu()),
        ],
    ),
];

/// The labels shown for one menu level: groups end in " >", and the level
/// ends with "Exit" (top) or "Back" (submenu).
fn shown_labels(items: &[Item], top: bool) -> Vec<String> {
    items
        .iter()
        .map(|item| match item {
            Item::Action(..) => item.label().to_string(),
            Item::Group(..) => format!("{} >", item.label()),
        })
        .chain([if top { EXIT } else { BACK }.to_string()])
        .collect()
}

fn menu(auth: Authorized) -> Result<()> {
    println!(
        "Limit Computer Time v{} - Configuration",
        env!("CARGO_PKG_VERSION")
    );
    println!("==================================\n");

    check_dependencies();

    let mut session = Session {
        cfg: load_config(),
        auth,
    };
    run_level(MENU, None, &mut session)?;
    println!("Goodbye!");
    Ok(())
}

/// Show one menu level until Back/Exit or Esc. `group` is None at the top.
fn run_level(items: &[Item], group: Option<&str>, session: &mut Session) -> Result<()> {
    let labels = shown_labels(items, group.is_none());
    let mut position = 0usize;
    loop {
        session.cfg = load_config();
        let prompt = match group {
            None => {
                print_current_settings(&session.cfg);
                let state = State::load(&paths().state);
                let running = state.is_some() && !state_is_stale(&paths().state);
                println!(
                    "{}",
                    status_line(state.as_ref(), running, &gate_status(&session.cfg.browsers).summary())
                );
                "Choose an option".to_string()
            }
            Some(name) => format!("{name} (Esc: back)"),
        };

        let Some(selection) = FuzzySelect::new()
            .with_prompt(prompt)
            .items(&labels)
            .default(position)
            .interact_opt()?
        else {
            return Ok(());
        };
        position = selection;

        match items.get(selection) {
            None => return Ok(()),
            Some(Item::Group(name, children)) => run_level(children, Some(name), session)?,
            Some(Item::Action(_, action)) => {
                // One failed action reports and returns to the menu.
                if let Err(e) = action(session) {
                    println!("Error: {e:#}");
                }
                println!();
            }
        }
    }
}

/// Send a request to the daemon and print what it did.
fn request_and_report(action: RequestKind, auth: Option<&Authorized>) -> Result<RequestOutcome> {
    let outcome = request::send(paths(), action, auth)?;
    if outcome.applied {
        println!("{}", outcome.message);
    } else {
        println!("Not changed: {}", outcome.message);
    }
    Ok(outcome)
}

fn cancel_break(session: &mut Session) -> Result<()> {
    request_and_report(RequestKind::CancelBreak, Some(&session.auth))?;
    Ok(())
}

fn add_extra_time(session: &mut Session) -> Result<()> {
    let minutes: u64 = Input::new()
        .with_prompt("Add how many minutes to today only")
        .default(30)
        .validate_with(|value: &u64| -> Result<(), String> {
            parse_minutes(&value.to_string())
                .map(|_| ())
                .map_err(|e| e.to_string())
        })
        .interact_text()?;
    request_and_report(RequestKind::AddMinutes { minutes }, Some(&session.auth))?;
    Ok(())
}

fn reset_today(session: &mut Session) -> Result<()> {
    if !Confirm::new()
        .with_prompt("Reset today's used time to 0 (full daily budget again, extra time dropped)?")
        .default(false)
        .interact()?
    {
        println!("Nothing changed.");
        return Ok(());
    }
    request_and_report(RequestKind::ResetToday, Some(&session.auth))?;
    Ok(())
}

fn load_config() -> Config {
    Config::load(&paths().config)
}

fn save_config(cfg: &Config) -> Result<()> {
    cfg.save(&paths().config)
}

fn toggle_youtube() -> Result<()> {
    let policy = PolicyPaths::system();
    let state = youtube::status(&policy);
    println!("\nYouTube is currently {}.", state.as_str());
    if state == youtube::BlockState::Blocked {
        if Confirm::new()
            .with_prompt("Unblock YouTube?")
            .default(false)
            .interact()?
        {
            unblock_youtube()?;
        }
    } else if Confirm::new()
        .with_prompt("Block YouTube in Firefox, Chromium and Chrome?")
        .default(true)
        .interact()?
    {
        block_youtube()?;
    }
    Ok(())
}

/// Same checks as `--set-password`: the current password first, then the new
/// one twice. The menu keeps working with the new password.
fn set_password_from_menu(session: &mut Session) -> Result<()> {
    session.auth = password::set(&password::path()?, None, None, &mut TerminalPrompt)?;
    println!("Password saved. The menu and loosening commands now ask for it.");
    Ok(())
}

fn unset_password_from_menu() -> Result<()> {
    if password::unset(&password::path()?, None, &mut TerminalPrompt)? {
        println!("Password removed.");
    } else {
        println!("No password is set.");
    }
    Ok(())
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

fn print_current_settings(cfg: &Config) {
    println!("Current settings (LCT v{}):", env!("CARGO_PKG_VERSION"));
    println!(
        "  Daily budget: {}h {}m",
        cfg.time.daily_hours, cfg.time.daily_minutes
    );
    match State::load(&paths().state) {
        Some(_) if state_is_stale(&paths().state) => {
            println!("  Remaining today: daemon not running (state file is stale)")
        }
        Some(state) => {
            let status = if state.expired {
                if state.grace_remaining_seconds > 0 {
                    format!(
                        " (expired, relock in {})",
                        format_hms(state.grace_remaining_seconds)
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
                format_hms(state.remaining_seconds),
                status
            );
            if state.extra_seconds > 0 {
                println!("  Extra time today: {}", format_seconds(state.extra_seconds));
            }
            if state.on_break {
                println!(
                    "  Time until break finishes: {}",
                    format_hms(state.break_remaining_seconds)
                );
            } else if state.stint_enabled {
                println!(
                    "  Time until next break: {}",
                    format_hms(state.stint_remaining_seconds)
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
    println!(
        "  YouTube: {}",
        youtube::status(&PolicyPaths::system()).as_str()
    );
    println!(
        "  Password: {}",
        if password::path().is_ok_and(|p| password::is_set(&p)) {
            "set"
        } else {
            "not set"
        }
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
        Err(_) => browser_gate::GateStatus::unknown(),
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
        .items(["off (pause at login)", "on_expiry", "disabled"])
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
    // systemd only accepts an absolute path here; a bare name is found via PATH.
    let condition = if Path::new(&bin).is_absolute() {
        format!("ConditionPathExists={bin}\n")
    } else {
        String::new()
    };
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
{condition}Before=graphical-session.target plasma-workspace.target plasma-workspace-wayland.target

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

    // A break only tightens, so it needs no password.
    request_and_report(RequestKind::Break { minutes }, None)?;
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
            .validate_with(|value: &String| parse_hhmm(value).map(|_| ()))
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
    if speak("Limit Computer Time audio test") {
        println!("Time alert command started.");
    } else {
        println!("Time alert failed. Install espeak-ng or speech-dispatcher.");
    }

    Ok(())
}

fn test_alarm() -> Result<()> {
    println!("Testing alarm...");
    if play_alarm() {
        println!("Alarm test command started.");
    } else {
        println!("Alarm test failed. Install pipewire-utils, pulseaudio-utils, or libcanberra.");
    }

    Ok(())
}

fn test_lock() -> Result<()> {
    if lock_screen() {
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
    paths().home.join(".config").join("environment.d")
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

fn systemd_user_dir() -> PathBuf {
    paths().home.join(".config").join("systemd").join("user")
}

fn autostart_dir() -> PathBuf {
    paths().home.join(".config").join("autostart")
}

fn service_path() -> PathBuf {
    systemd_user_dir().join(SERVICE_NAME)
}

fn overlay_desktop_path() -> PathBuf {
    autostart_dir().join(OVERLAY_DESKTOP_FILE)
}

fn plasma_user_shells_dir() -> PathBuf {
    paths().home
        .join(".local")
        .join("share")
        .join("plasma")
        .join("shells")
}

fn lockscreen_shell_override_dir() -> PathBuf {
    plasma_user_shells_dir().join(PLASMA_DESKTOP_SHELL_PACKAGE)
}

fn legacy_lockscreen_package_dir() -> PathBuf {
    paths().home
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
    let state_url = path_to_file_url(&paths().state);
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
        quote_desktop_arg(&paths().state.to_string_lossy()),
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
        .arg(&paths().state)
        .arg("--position")
        .arg(&cfg.overlay.position)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("Failed to start timer-overlay now ({bin})"))?;

    fs::create_dir_all(&paths().config_dir).context("Failed to create config directory")?;
    fs::write(&paths().overlay_pid, child.id().to_string()).context("Failed to write overlay PID")?;
    println!("Overlay started in the current Wayland session.");
    Ok(())
}

fn stop_overlay_now() -> Result<()> {
    let path = &paths().overlay_pid;
    if let Ok(pid) = fs::read_to_string(path)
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

        let written = cfg.to_toml().expect("serialize");
        assert!(written.contains("[browsers]"), "section missing:\n{written}");

        let parsed = Config::from_toml(&written).expect("parse");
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
        let cfg = Config::from_toml(legacy).expect("legacy config must load");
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
        let cfg = Config::from_toml(newer).expect("forward-compatible");
        assert!(cfg.browsers.enabled);
        assert_eq!(cfg.browsers.names, vec!["firefox".to_string()]);
    }

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn no_arguments_opens_the_menu() {
        let cli = parse_cli(&[]).unwrap();
        assert_eq!(cli.command, Cmd::Menu);
        assert_eq!(cli.password, None);
    }

    #[test]
    fn password_flags_parse_in_both_forms() {
        let cli = parse_cli(&args(&["--password", "a b", "--unblock-youtube"])).unwrap();
        assert_eq!(cli.command, Cmd::UnblockYoutube);
        assert_eq!(cli.password.as_deref(), Some("a b"));

        let cli = parse_cli(&args(&["--set-password", "--password=old", "--new-password=x=y"]))
            .unwrap();
        assert_eq!(cli.command, Cmd::SetPassword);
        assert_eq!(cli.password.as_deref(), Some("old"));
        assert_eq!(cli.new_password.as_deref(), Some("x=y"));
    }

    #[test]
    fn bad_command_lines_are_rejected() {
        assert!(parse_cli(&args(&["--password"])).is_err());
        assert!(parse_cli(&args(&["--bogus"])).is_err());
        assert!(parse_cli(&args(&["--set-password", "--unset-password"])).is_err());
        assert!(parse_cli(&args(&["--new-password", "x"])).is_err());
    }

    #[test]
    fn every_youtube_and_password_command_parses() {
        for (flag, cmd) in [
            ("--set-password", Cmd::SetPassword),
            ("--unset-password", Cmd::UnsetPassword),
            ("--block-youtube", Cmd::BlockYoutube),
            ("--unblock-youtube", Cmd::UnblockYoutube),
            ("--youtube-status", Cmd::YoutubeStatus),
            ("--help", Cmd::Help),
            ("--version", Cmd::Version),
        ] {
            assert_eq!(parse_cli(&args(&[flag])).unwrap().command, cmd);
        }
    }

    /// Every action label in the menu tree, depth first.
    fn all_actions(items: &[Item], out: &mut Vec<&'static str>) {
        for item in items {
            match item {
                Item::Action(label, _) => out.push(label),
                Item::Group(_, children) => all_actions(children, out),
            }
        }
    }

    /// The 28 actions of the v4 flat menu plus the three new ones.
    const EXPECTED_ACTIONS: [&str; 31] = [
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
        "Block/unblock YouTube",
        "Set/change password",
        "Remove password",
        "Cancel break",
        "Add extra time today",
        "Reset today's usage",
    ];

    #[test]
    fn every_action_is_reachable_exactly_once() {
        let mut found = Vec::new();
        all_actions(MENU, &mut found);
        let mut sorted = found.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), found.len(), "duplicate action in {found:?}");
        let mut expected = EXPECTED_ACTIONS.to_vec();
        expected.sort();
        assert_eq!(sorted, expected);
    }

    #[test]
    fn top_level_is_short_and_in_order() {
        let top = shown_labels(MENU, true);
        assert!(top.len() <= 10, "{top:?}");
        assert_eq!(
            top,
            [
                "Have a break now",
                "Cancel break",
                "Limits >",
                "Unlock grace period and maximum stint settings >",
                "Browsers >",
                "Overlay and sound >",
                "Tests >",
                "Service >",
                "Password >",
                "Exit",
            ]
        );
    }

    #[test]
    fn every_group_has_back_and_no_nested_groups_or_empty_groups() {
        for item in MENU {
            if let Item::Group(name, children) = item {
                assert!(!children.is_empty(), "{name} is empty");
                let shown = shown_labels(children, false);
                assert_eq!(shown.last().map(String::as_str), Some(BACK), "{name}");
                assert_eq!(shown.iter().filter(|l| *l == BACK || *l == EXIT).count(), 1);
                assert!(
                    children.iter().all(|c| matches!(c, Item::Action(..))),
                    "{name} has a nested group"
                );
            }
        }
    }

    #[test]
    fn new_actions_sit_where_the_spec_puts_them() {
        let group = |name: &str| -> Vec<&'static str> {
            MENU.iter()
                .find_map(|item| match item {
                    Item::Group(n, children) if *n == name => {
                        Some(children.iter().map(Item::label).collect())
                    }
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(
            group("Limits"),
            [
                "Set daily time budget",
                "Add extra time today",
                "Reset today's usage",
                "Set earliest start time"
            ]
        );
        assert_eq!(group("Tests"), ["Test time alert now", "Test alarm now", "Test lock now"]);
        assert_eq!(group("Password"), ["Set/change password", "Remove password"]);
    }

    #[test]
    fn daemon_commands_parse() {
        let cli = parse_cli(&args(&["--cancel-break", "--password", "pw", "--json"])).unwrap();
        assert_eq!(cli.command, Cmd::Daemon(RequestKind::CancelBreak));
        assert!(cli.json);
        assert_eq!(
            parse_cli(&args(&["--add-minutes", "30"])).unwrap().command,
            Cmd::Daemon(RequestKind::AddMinutes { minutes: 30 })
        );
        assert_eq!(
            parse_cli(&args(&["--add-minutes=45"])).unwrap().command,
            Cmd::Daemon(RequestKind::AddMinutes { minutes: 45 })
        );
        assert_eq!(
            parse_cli(&args(&["--reset-today"])).unwrap().command,
            Cmd::Daemon(RequestKind::ResetToday)
        );
        assert_eq!(parse_cli(&args(&["--status", "--json"])).unwrap().command, Cmd::Status);
        assert_eq!(
            parse_cli(&args(&["--break", "15"])).unwrap().command,
            Cmd::Daemon(RequestKind::Break { minutes: 15 })
        );

        for bad in [
            &["--add-minutes"][..],
            &["--add-minutes", "0"],
            &["--add-minutes", "-5"],
            &["--add-minutes", "1441"],
            &["--add-minutes", "ten"],
            &["--break", "0"],
            &["--cancel-break", "--reset-today"],
            &["--json"],
            &["--json", "--set-password"],
        ] {
            assert!(parse_cli(&args(bad)).is_err(), "{bad:?}");
        }
    }

    /// The menu's three loosening actions send the password that opened the
    /// menu, and the daemon checks it: they are applied with the right
    /// password and refused once it no longer matches. A fake daemon thread
    /// stands in for `lct` here; the real daemon is driven end to end in
    /// tests/daemon_cli.rs. The menu itself is behind the launch gate
    /// (tests/password_cli.rs), and a [`Session`] cannot exist without the
    /// [`Authorized`] token that gate hands out.
    #[test]
    fn menu_actions_carry_the_menu_password_to_the_daemon() {
        use lct_common::request::drain;
        use std::time::Duration;

        let home = lct_common::testutil::TempDir::new("tui-menu-gate");
        let p = PATHS.get_or_init(|| Paths::under(home.path())).clone();
        password::write(&p.password, "pw").unwrap();
        let mut state: State = serde_json::from_str(r#"{"date":"2026-12-05"}"#).unwrap();
        state.save(&p.state).unwrap();

        struct NoPrompt;
        impl password::Prompt for NoPrompt {
            fn ask(&mut self, _: &str) -> Result<String> {
                bail!("no terminal")
            }
        }
        let mut session = Session {
            cfg: Config::default(),
            auth: password::authorize(&p.password, Some("pw"), &mut NoPrompt).unwrap(),
        };

        // Answers each request with whether its password matched.
        let fake_daemon = |count: usize| {
            let daemon_paths = p.clone();
            thread::spawn(move || {
                let mut seen = Vec::new();
                for _ in 0..200 {
                    for r in drain(&daemon_paths.requests) {
                        let ok = password::matches(&daemon_paths.password, r.password.as_deref());
                        let mut st = State::load(&daemon_paths.state).unwrap();
                        st.record(RequestOutcome {
                            id: r.id.clone(),
                            applied: ok,
                            message: String::new(),
                        });
                        st.save(&daemon_paths.state).unwrap();
                        seen.push((r.action, ok));
                    }
                    if seen.len() == count {
                        return seen;
                    }
                    thread::sleep(Duration::from_millis(25));
                }
                panic!("only got {seen:?}");
            })
        };

        let actions = [
            RequestKind::CancelBreak,
            RequestKind::AddMinutes { minutes: 30 },
            RequestKind::ResetToday,
        ];
        let daemon = fake_daemon(actions.len());
        cancel_break(&mut session).unwrap();
        for action in &actions[1..] {
            assert!(request_and_report(*action, Some(&session.auth)).unwrap().applied);
        }
        let seen = daemon.join().unwrap();
        assert_eq!(seen, actions.iter().map(|a| (*a, true)).collect::<Vec<_>>());

        // The password was changed elsewhere after the menu opened: refused.
        password::write(&p.password, "other").unwrap();
        let daemon = fake_daemon(actions.len());
        for action in actions {
            assert!(!request_and_report(action, Some(&session.auth)).unwrap().applied);
        }
        assert!(daemon.join().unwrap().iter().all(|(_, ok)| !ok));

        // Without a token nothing is even sent.
        assert!(request_and_report(RequestKind::ResetToday, None).is_err());
    }

    #[test]
    fn status_line_covers_break_extra_and_stopped_daemon() {
        let mut state: State = serde_json::from_str(r#"{"date":"2026-12-05"}"#).unwrap();
        state.remaining_seconds = 3600;
        assert_eq!(
            status_line(Some(&state), true, "browsers enabled"),
            "Status: 01:00:00 left today | no break | browsers enabled"
        );
        state.extra_seconds = 1800;
        state.on_break = true;
        state.break_remaining_seconds = 600;
        assert_eq!(
            status_line(Some(&state), true, "browsers paused (until enabled)"),
            "Status: 01:00:00 left today (incl. 30m extra) | on break, 00:10:00 to go | browsers paused (until enabled)"
        );
        assert!(status_line(Some(&state), false, "x").contains("daemon not running"));
        assert!(status_line(None, true, "x").contains("daemon not running"));
    }

}
