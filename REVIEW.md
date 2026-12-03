# Code review: limit-computer-time workspace (v3 + browser-gate merge)

Scope: `lct`, `limit-computer-time-tui`, `browser-gate`, `timer-overlay`, README, PKGBUILD.
Base: `browser-gate-merge` @ 03b8132. Every crate was read end to end.

Threat model used for this review: a small child who can read, write and use a
terminal a little. This is not a security product. Anything a child can undo by
editing their own files is noted, not "fixed".

Each finding has an id. Bugs (B) change behaviour when fixed; everything else is
a no-behaviour-change cleanup. The fix column says what was done on
`deslop-password`.

## Bugs

| id | where | finding | fix |
|----|-------|---------|-----|
| B1 | lct + TUI | Config writes are plain `fs::write` (truncate, then write). The daemon re-reads the config every second; a read between truncate and write can parse as a *valid but partial* TOML (for example only `[time]`), so missing sections fall back to defaults for one tick. With stint mode on, that one tick runs `apply_stint_change` with stint disabled and silently ends a running break. | All config writes go through one atomic temp-file + rename helper. |
| B2 | lct + TUI | The daemon and the TUI each have their own `Config` struct. The TUI's has `browsers.quick_minutes`, the daemon's does not, and the daemon rewrites the config on start, so every daemon restart drops the TUI's saved "pause for N minutes" value. | One shared `Config` in `lct-common`. |
| B3 | lct | Changing the daily budget sets `remaining` to the full new budget. Lowering 5h to 4h after 3h of use gives 4 more hours instead of 1. | Keep the time already used: `remaining = new_budget - used`, expired if that is 0. |
| B4 | lct | The 5-minute alarm flag (`alarm_active`) is set once and never cleared until midnight. If a parent adds time after the alarm started, the alarm keeps ringing every 10 s for the whole extra time. | The alarm is derived from `remaining <= 5 min`; cue history is cleared when the budget changes. |
| B5 | lct | `apply_earliest_start_change` only updates `start_remaining_seconds` while the start time is still ahead. If a tick skips the exact second the gate opens (ticks take 1 s plus the qdbus calls), or the parent removes `earliest_start`, a stale non-zero value stays. The overlay then keeps showing "Start: …" and, when unlocked, the gate relocks the screen once more. | Set it to 0 once the gate has passed or is unset. |
| B6 | browser-gate | `launch` (self-heal when a paused launcher is clicked but the gate is on) allows only `firefox`/`chromium`: the second half of the check re-tests the same default list, so it is dead. A configured browser such as `librewolf` can never self-heal. | Allow any name that has a system `.desktop` file and no path separator; still launched only from `/usr/bin`. |
| B7 | browser-gate | The CLI ignores the configured browser list. `browser-gate on` without `--browser` resumes only firefox and chromium, so a configured third browser stays paused. | Default names come from `[browsers].names` in the LCT config, falling back to firefox + chromium. |
| B8 | browser-gate | `wake_at` is reported even when the auto-resume deadline is already in the past. | Only reported while the deadline is ahead. |
| B9 | TUI | `browser-gate-lock.service` always writes `ConditionPathExists={bin}`. When no sibling binary is found, `bin` is the bare name `browser-gate`, systemd rejects the non-absolute path and the unit never runs. | Only emitted for an absolute path. |
| B10 | PKGBUILD | `optdepends+=(zenity …)` comes before `optdepends=(…)`, which overwrites it, so zenity is never listed. | One `optdepends` array. |
| B11 | browser-gate | `--browser` with no value is silently ignored. | Usage error. |
| B12 | TUI | Any failing menu action (for example "Pause browsers now" with no browser installed, or a systemctl error) ends the whole TUI with an error. | The error is printed and the menu comes back. |
| B13 | TUI | Every command-line argument is silently ignored, so a typo such as `--hepl` opens the menu. | Unknown arguments are an error; `--help` and `--version` added. |

## Dead code, duplication, over-engineering

| id | where | finding | fix |
|----|-------|---------|-----|
| D1 | lct + TUI | Full copies of every config struct, default and default fn (about 250 lines each), already drifted once (B2). | Moved to `lct-common::config`. |
| D2 | lct + TUI | Duplicate `State` / `TimerState`, break request, state paths, stale-state check, `format_hms`/`format_time`. | `lct-common::state`, `lct-common::paths`. |
| D3 | lct + TUI | Duplicate screen lock, alarm and speech fallback chains. | `lct-common::desktop`. |
| D4 | TUI + browser-gate | `find_binary` and `browser_gate::resolve_bin` do the same thing. | One `desktop::find_binary`. |
| D5 | TUI | `which` shells out to `sh -c "command -v …"`. | Plain `PATH` scan. |
| D6 | TUI | Menu dispatch by numeric index (`0 => …, 25 => …`), easy to get out of step with the label list. | Menu is a list of actions; labels and dispatch come from one place. |
| D7 | TUI | `TimerState.start_remaining_seconds` read and marked `#[allow(dead_code)]`. | Gone with D2. |
| D8 | TUI | Earliest-start validator parses hours/minutes then `let _ = h; let _ = m;`. Same parser exists in the daemon. | Shared `parse_hhmm`. |
| D9 | lct | `sync_browser_policy` matches `Some(false) \| None`; `None` is already returned earlier. | Removed. |
| D10 | browser-gate | `serde`, `serde_json` dependencies unused (clippy `unused dependency`). `let _ = s;` in `on`. Undocumented `restart` subcommand (pause then resume: an ungated way to turn browsers back on). | Removed. |
| D11 | browser-gate | "is this override ours" first-line check written three times. | One helper. |
| D12 | TUI | `gate_status` builds an "unknown" `GateStatus` by hand. | `GateStatus::unknown()`. |

## Misleading comments and naming

| id | where | finding | fix |
|----|-------|---------|-----|
| C1 | TUI | `quick_minutes` doc: "Minutes after the fix above for the TUI's quick …". `default_browser_lock_min_minutes` does not match the field name. | Rewritten / renamed. |
| C2 | TUI | `BrowserConfig` doc says mode `"off"` means "parent sets the budget". It means browsers are paused at every login. | Rewritten. |
| C3 | TUI | `home_dir()` silently falls back to `.` when `HOME` is unset, so config is written into the current directory. The daemon errors instead. | Both error. |

## unwrap / panic risks

- `lct`: `date.and_hms_opt(0, 0, 0).unwrap()` cannot fail (midnight always exists). `policy.deadline.expect(...)` is set on the line above. Both kept.
- `lct`: `write_state(...)?` inside the loop ends the daemon on a write error; systemd restarts it (`Restart=on-failure`). Kept, noted.
- No other `unwrap`/`expect` outside tests.

## Clippy

Before: `cargo clippy -p lct -p limit-computer-time-tui -p browser-gate` gave unused dependency `serde_json` (browser-gate), manual `div_ceil` (browser-gate) and a needless borrow (TUI). After: no warnings with `--all-targets` on those crates and `lct-common`.

## README drift

- Runtime package names: README says `qdbusqt6`, `qdbusqt5`, `pipewire-alsa`, `logind`; PKGBUILD and the TUI use `qt6-tools`, `pipewire`, `libpulse`, `libcanberra`, `systemd`.
- `time.earliest_start` and `browsers.quick_minutes` are in the code but not in the README config.
- `browser-gate on` etc. ignored the configured list (B7); README implied otherwise.

## Known limits (not fixed, by design)

- The config, state and password files live in the child's own home and are writable by the child. A child who edits them, deletes the browser override files, or runs `systemctl --user stop lct.service` gets around the limits. The password guards the LCT tools, not the files.
- `browser-gate _tick` is ungated: it only resumes once a deadline a parent set has passed.
- `timer-overlay` keeps its own small state reader. It needs `gtk-layer-shell`, which is not installed on the review box, so it was not rebuilt here; only its version was bumped.

## Added on this branch

- Plaintext parent password (`~/.config/lct/password`, mode 0600) with
  `--set-password` / `--unset-password`, a launch gate on the TUI, and a gate
  on every loosening command outside the TUI. Coverage:

  | path | loosens? | gated by |
  |------|----------|----------|
  | TUI menu (budget, breaks, stint, grace, earliest start, overlay/audio, service start/stop/autostart, lock-screen timer, browser pause/resume/settings, YouTube toggle, password change/remove) | yes | launch gate before any menu |
  | `limit-computer-time-tui --set-password` / `--unset-password` | yes | current password |
  | `limit-computer-time-tui --unblock-youtube` | yes | password |
  | `limit-computer-time-tui --block-youtube`, `--youtube-status`, `--help`, `--version` | no | open |
  | `browser-gate on` / `enable` / `allow`, `toggle` | yes | password |
  | `browser-gate off N` while already paused | yes (replaces a longer pause) | password |
  | `browser-gate off` / `off N` while running, `status`, `test` | no | open |
  | `browser-gate _tick` (internal) | only after a parent-set deadline | open, see known limits |
  | `browser-gate _clicked` (internal) | launches only while the gate state is "on" | open |
  | `lct` daemon | no command line | n/a |

- YouTube block via system browser policies, merged into existing policy
  files; unblock is password-gated.
