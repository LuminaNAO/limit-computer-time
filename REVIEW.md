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
| B14 | timer-overlay | The overlay takes clicks and scrolls again after gtk-layer-shell re-creates its surface (monitor added/removed). Details below. | Widget-level empty input shape, re-applied on every map and size change; compositor test. |

### B14: the overlay blocks clicks after its surface is re-created (round 2)

Symptom: on KDE Plasma Wayland the countdown overlay can stop letting clicks
and scrolls through to the window under it, although `timer-overlay` set an
empty input region (efe383e).

Cause, read from the GTK 3.24.52 and gtk-layer-shell 0.10.1 sources and
reproduced with the real overlay in headless sway 1.12, and with a minimal
GTK layer-shell window doing the same calls in KWin 6.8
(`kwin_wayland --virtual`, clicks through `org_kde_kwin_fake_input`):

1. The overlay called `gdk_window_input_shape_combine_region(empty)` on the
   GdkWindow directly, once on realize and once after `show_all`.
2. GDK's Wayland backend only stores that region and marks it dirty; it is
   sent with `wl_surface.set_input_region` on the next commit of the
   *current* `wl_surface`, and then not again.
3. gtk-layer-shell remaps the window (`gtk_widget_hide` + `gtk_widget_show`)
   whenever a monitor is added or removed (`monitor-added`/`monitor-removed`
   on the display, and on namespace/monitor changes). Hide destroys the
   `wl_surface` (`gdk_wayland_window_hide_surface`), show creates a new one.
   The window stays realized, so the realize handler does not run again.
4. A new `wl_surface` starts with the default input region, which is
   infinite. GDK still holds the empty region but it is no longer dirty, so
   it is never sent for the new surface. From then on the overlay takes every
   click and scroll on its area until it is restarted.

Monitor hot-plug, a screen turning off and on, docking, or KScreen
re-applying a layout all trigger this on a real Plasma desktop. Ruled out:
size changes when the countdown text gets wider (a width change keeps the
same `wl_surface`; tested), GTK re-applying a widget-level shape (the overlay
is not client-decorated, so GTK sets no CSD input shape), RGBA/app-paintable
and the layer-shell margins (they do not change the input region; the empty
region covers the whole surface either way). At start the overlay was
already click-through: all four positions in sway, bottom-right in KWin.

Fix: the empty region is set with the widget-level
`gtk_widget_input_shape_combine_region`, which GTK stores on the widget and
re-applies on every realize, and is set again on every `map` (a new
`wl_surface` gets it before its first commit) and on every size change.
Keyboard mode stays `None`, the layer stays `Overlay`; only input passes
through.

Test: `timer-overlay/tests/click_through.rs` (ignored by default, needs
`sway`, `swaymsg`, `grim`). It starts a private headless sway, puts a
click-logging window under the overlay, drives a wlr virtual pointer, and in
each of the four positions checks click and scroll at start, after the text
widens, on the newly covered area, after the surface is re-created by adding
and unplugging an output, and after a resize on the new surface. It also
checks the overlay is still drawn. It fails on 69bacbd ("after the surface
was re-created") and passes on the fix.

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
- `timer-overlay` keeps its own small state reader (it has no other dependency on the shared crate).

## Added on this branch

- Plaintext parent password (`~/.config/lct/password`, mode 0600) with
  `--set-password` / `--unset-password`, a launch gate on the TUI, and a gate
  on every loosening command outside the TUI. Coverage:

  | path | loosens? | gated by |
  |------|----------|----------|
  | TUI menu (budget, breaks, stint, grace, earliest start, overlay/audio, service start/stop/autostart, lock-screen timer, browser pause/resume/settings, YouTube toggle, password change/remove) | yes | launch gate before any menu |
  | TUI menu: Cancel break, Add extra time today, Reset today's usage | yes | launch gate, and the daemon re-checks the password carried in the request |
  | `limit-computer-time-tui --set-password` / `--unset-password` | yes | current password |
  | `limit-computer-time-tui --unblock-youtube` | yes | password |
  | `limit-computer-time-tui --cancel-break`, `--add-minutes N`, `--reset-today` | yes | password in the TUI, then re-checked by the daemon |
  | request file written by hand into `~/.config/lct/requests/` (cancel break, add minutes, reset today) | yes | the daemon checks its password against the password file; refused without it |
  | `limit-computer-time-tui --break N`, Have a break now, a hand-written break request | no (only tightens) | open |
  | `limit-computer-time-tui --block-youtube`, `--youtube-status`, `--status`, `--help`, `--version` | no | open |
  | `browser-gate on` / `enable` / `allow`, `toggle` | yes | password |
  | `browser-gate off N` while already paused | yes (replaces a longer pause) | password |
  | `browser-gate off` / `off N` while running, `status`, `test` | no | open |
  | `browser-gate _tick` (internal) | only after a parent-set deadline | open, see known limits |
  | `browser-gate _clicked` (internal) | launches only while the gate state is "on" | open |
  | `lct` daemon | no command line | n/a |

- YouTube block via system browser policies, merged into existing policy
  files; unblock is password-gated.

## Added on `menus` (v5)

- The TUI's 28 flat menu entries are grouped: a short top level (Have a
  break now, Cancel break, seven groups, Exit) with a status line above it.
  One table (`MENU`) holds every label and handler and is the only dispatch;
  tests check that each of the 31 actions appears exactly once, the top
  level has at most 10 entries, and every group ends in Back.
- Three new daemon-applied actions: Cancel break, Add extra time today,
  Reset today's usage. The TUI and the command line (`--cancel-break`,
  `--add-minutes N`, `--reset-today`, plus `--break N` and `--status`) send
  the same request; the daemon is still the only writer of `state.json`.
- `break-request.json` is replaced by a request directory
  (`~/.config/lct/requests/`, one 0600 file per request). The daemon claims
  each file by rename, applies it, and records the outcome by id in
  `state.json`; the client waits for that outcome and withdraws an
  unanswered request, so a request never lands late. Requests from an
  earlier day or older than a minute are ignored, so extra time cannot carry
  past midnight.
- Extra time is `state.extra_seconds`. Used time is budget + extra -
  remaining, so a budget edit later in the day keeps the extra time, and
  midnight starts a fresh state with no extra.
- Loosening requests carry the password; the daemon re-checks it against
  the password file (an unreadable file fails closed). `password::authorize`
  now returns an `Authorized` token and `request::send` refuses a loosening
  request without one.

Known limit (same as before): the child owns the password file, so a child
who can edit files can still get round this.
