# Code review: limit-computer-time workspace (v3 + browser-gate merge, through v8)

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

## Added on `dev` (v6): terminal sudo for the one root-needing action

Bug (reported): as a normal user, Browsers > Block/unblock YouTube asked
"Block YouTube ...?", then failed with "browser policies live in /etc and
need root: run with sudo", the error scrolled away under the redrawn menu,
and the menu still said "not blocked". The question came before anything
knew whether the write could work.

Fix, in `lct-common::elevate` and the TUI's `change_youtube`:

- Decide per action. Probe first: already root, or every policy directory
  (or its nearest existing parent) writable, means no sudo. Otherwise, with
  a terminal, sudo is made ready *before* the question: `sudo -n true`
  (cached ticket, no prompt), else `sudo -v` on the terminal (one prompt).
  With no terminal it stops and says what to run. The menu label shows
  `(needs sudo)` from the same live probe.
- Only the privileged step runs as root:
  `sudo -p <prompt> -- <absolute path from /proc/self/exe> --elevated-block-youtube`
  (or `--elevated-unblock-youtube`). No shell, no user-controlled argv. The
  TUI itself never runs as root and warns when the whole menu is started
  under sudo.
- sudo owns its prompt on the tty; LCT never reads, stores or logs the sudo
  password. No GUI path: `-A` is never passed, and `SUDO_ASKPASS`,
  `DISPLAY` and `WAYLAND_DISPLAY` are removed from sudo's environment
  (sudo only falls back to askpass with no tty, which is never the case
  here, but this closes it anyway).
- The parent password for an unblock is checked in the TUI, then written
  to the elevated step's standard input (never argv or environment;
  `LCT_PASSWORD`/`LCT_NEW_PASSWORD` are removed from sudo's environment).
  The elevated step resolves the invoking user's password file through
  `SUDO_USER` and checks it again itself; a wrong, empty or missing
  password exits 3 and changes nothing. It ignores `LCT_PASSWORD`, takes no
  other arguments and refuses `--password`.
- "Sometimes root": a writable directory with a root-only file in it
  (for example a 0600 `policies.json` owned by root) fails with a permission
  error in-process; the TUI then takes the sudo route for the same
  (idempotent) change. A command that would change nothing ("already
  blocked") asks for no sudo at all.
- Afterwards the policy files are read back and the real state is shown
  ("YouTube is now blocked"). A policy file this account cannot read now
  shows as "unknown" instead of silently "not blocked"; the menu then asks
  which change to make.
- Failures (no terminal, three wrong sudo passwords, not in sudoers, sudo
  missing) say what happened, that nothing changed, and what to run
  instead; in the menu the message stays until Enter, then the menu comes
  back with the state re-read.
- CLI parity: `--block-youtube` / `--unblock-youtube` from a terminal take
  the same route; with no terminal they print the hint and exit 1.
- Tests only: `LCT_SUDO` names a sudo stand-in. It is honoured only with
  `LCT_POLICY_ROOT`, and with `LCT_POLICY_ROOT` the real sudo is refused
  (it would reset the environment and write to `/etc`).

### Root needs of every action

Checked by reading each handler. "home" is the invoking user's home; all
of these run as that user.

| action (menu / CLI) | writes or runs | needs root? | why |
|---------------------|----------------|-------------|-----|
| Block/unblock YouTube, `--block-youtube`, `--unblock-youtube` | `/etc/firefox/policies/policies.json`, `/etc/chromium/policies/managed/*.json`, `/etc/opt/chrome/policies/managed/*.json`, `/etc/brave/policies/managed/*.json` (v7) | **yes, unless** already root, or an admin made those directories (and files) writable, or `LCT_POLICY_ROOT` (tests) | system browser policies are the only thing a child cannot undo from their own account. Elevated per action through terminal sudo |
| `--youtube-status`, YouTube line in the settings | reads the same files | no | world-readable normally; an unreadable file shows "unknown" |
| Have a break now, Cancel break, Add extra time today, Reset today's usage, `--break`, `--cancel-break`, `--add-minutes`, `--reset-today` | request file in `~/.config/lct/requests/`, read `state.json` | no | user files; the user's own daemon applies them |
| Limits, grace and stint settings, overlay position, audio cues | `~/.config/lct/config.toml` | no | user file |
| Enable/disable overlay | config, `~/.config/systemd/user/lct-overlay.service`, `systemctl --user enable`/`disable --now` (v8) | no | user unit; systemd stops its own unit |
| Pause browsers now / for N minutes, Enable browsers now | `~/.local/share/applications/*.desktop` overrides, `~/.config/browser-gate/` (via browser-gate); reads `/usr/share/applications` | no | user-level launcher overrides by design (no root, survive upgrades) |
| Enable/disable browser lock, Set browser lock behaviour, Set browser list | config, `~/.config/systemd/user/browser-gate-lock.service`, `systemctl --user` | no | user unit, user manager |
| Install/update lock screen timer, Remove lock screen timer | copies `/usr/share/plasma/shells/org.kde.plasma.desktop` (read) to `~/.local/share/plasma/shells/`, `~/.config/environment.d/lct.conf`, `kbuildsycoca6` | no | user-local Plasma shell override |
| Test time alert / alarm / lock | speech, sound player, `qdbus`/`loginctl lock-session` in the user session | no | user session; under root they would miss the session |
| Enable/disable autostart, Start/Stop service now | `~/.config/systemd/user/lct.service` and `lct-overlay.service`, `systemctl --user` only (v8: no `pgrep`/`kill`) | no | user units; root would act on root's user manager |
| Set/change password, Remove password, `--set-password`, `--unset-password` | `~/.config/lct/password` | no | user file. If an earlier run under sudo left it root-owned, the error says `sudo chown -R "$USER": ~/.config/lct`; LCT does not elevate for the user's own files (that would leave more root-owned files) |
| `--status`, `--help`, `--version`, dependency check | reads state/config, `ldconfig -p` | no | read only |
| `browser-gate` (all commands) | user launcher overrides and state | no | user files |
| `lct` daemon | user state, user session lock | no | user service |

So exactly one action elevates; a unit test (`only_the_youtube_toggle_may_elevate`)
pins that the menu has no other root item.

### Tests

- `lct-common::elevate`: route table (root / writable / not writable /
  no tty), sudo never set up on the direct or no-terminal routes, cached
  ticket means no prompt, one prompt then reuse, refusal and setup failure
  reported, test stand-in only with a test root and never the real sudo
  with one, secret read as one bounded line.
- `youtube`: the writable probe walks to the nearest existing directory;
  one read-only policy directory is enough to need root; unreadable file is
  "unknown".
- TUI unit tests with a fake `Sudo`: writable root never touches sudo; on
  a read-only root sudo is prompted *before* the question and only the
  step runs (with the password for unblock, none for block); refusal stops
  before the question with the exact command to run; no terminal never
  starts sudo; declining changes nothing; writable directory with a
  root-only file falls back to sudo; `(needs sudo)` follows the probe;
  internal flags take nothing else and are not in `--help`.
- `tests/sudo_cli.rs` (temp HOME, empty PATH, read-only temp policy root,
  `tests/fake-sudo.sh` via `LCT_SUDO`, TUI on a pseudo-terminal that is its
  controlling tty): CLI block with one wrong then right sudo password; the
  child's argv is exactly `<abs exe> --elevated-block-youtube`, no `-A`,
  no shell; already blocked asks no sudo; CLI unblock asks the parent
  password, reuses the ticket, and neither password appears in the argv or
  environment of sudo or of the elevated child (`/proc/<pid>/cmdline` and
  `environ`, captured while the child waits on stdin), nor `SUDO_ASKPASS`,
  `DISPLAY`, `WAYLAND_DISPLAY`; no terminal prints the hint and never
  starts sudo; writable root never starts sudo; three wrong passwords and
  not-in-sudoers change nothing and say what to run; the menu blocks and
  unblocks with one sudo prompt and shows the real state at each step; a
  refusal in the menu stays until Enter and returns to the menu; the
  elevated step refuses a missing, empty or wrong password and ignores
  `LCT_PASSWORD`; the stand-in without a test root is refused.

Known limits: sudo's own I/O logging (`log_input`), if an admin turned it
on, records what goes to the elevated step's standard input, including the
parent password for an unblock. A `timestamp_timeout=0` sudoers setting
means sudo asks again for the step itself (on the tty, which still works).

## Added on `dev` (v7): Brave

Request: add Brave to the YouTube block and to every browser feature.

Problem found on the way: browser-gate used one name per browser for the
`.desktop` override, `pkill -TERM -x <name>` and `/usr/bin/<name>`. That is
right for Firefox and Chromium only. Brave on Arch is
`brave-browser.desktop`, `/usr/bin/brave` (a wrapper script) and runs as the
process `brave` (`/opt/brave-bin/brave`); Google Chrome is
`google-chrome.desktop`, `/usr/bin/google-chrome-stable` and runs as
`chrome`. Closing Brave by its `.desktop` name would have closed nothing.

Fix: one known-browser table, `lct_common::browsers::KNOWN`, is the single
source of truth: per browser the label, `.desktop` id, process names,
launchers in `/usr/bin` and policy location. There is no separate path for
names outside it; such names are skipped.

- YouTube: `PolicyPaths::under` builds the Firefox file and the managed
  directories (Chromium, Chrome, Brave `/etc/brave/policies/managed`) from
  the table. Same merge rules, same `lct-youtube.json` file, same writable
  probe (now including the Brave directory), same sudo path: the elevated
  step is still only `--elevated-block-youtube` /
  `--elevated-unblock-youtube` with no other arguments; the only new root
  write is the extra directory.
- Status rule: block and unblock write every location; status counts only
  installed browsers (menu entry in `usr/share/applications` or a launcher
  in `usr/bin`, under the policy root), so a browser that is not installed
  never leaves it "partly blocked". "Not blocked" means no entry anywhere,
  so "already not blocked" never skips an unblock that has something to
  remove. With no known browser installed, every location counts.
- browser-gate works on table entries: the override is
  `<desktop_id>.desktop`, closing signals the table's process names
  (`brave`, `chrome`), self-heal starts the first existing launcher from
  the table (only from `/usr/bin`, only for a known browser with a system
  `.desktop` file). The `pkill` program is a field on `Gate` (None in unit
  tests, a logging stand-in in the close tests), so no test signals a real
  process.
- Default list (no `names` key): every table entry, `firefox chromium
  google-chrome brave-browser`. A v6 config loads as it is: its `names`
  are read through the table like any list.
- TUI "Set browser list" is a tick list of the known browsers installed
  here, the listed ones ticked. Help texts name Brave; browser-gate help
  lists the table.

No new gate or elevation: browser-gate's password rules (`loosens`) and the
TUI's root items are unchanged (`only_the_youtube_toggle_may_elevate`
still passes).

### Tests

- `browsers`: brave-browser -> process `brave`, launcher `brave`, policy
  dir; google-chrome -> `chrome`; firefox and chromium one name; only
  `.desktop` ids name a browser; resolve keeps known browsers once in
  order; default list is the table; installed detection by menu entry or
  launcher.
- `youtube` (temp `LCT_POLICY_ROOT`): Brave dir is written, merged into an
  existing `URLBlocklist` file with other keys and files untouched, and
  restored exactly on unblock; status with Brave not installed ignores its
  missing entry, with Brave installed reports "partly blocked" until
  blocked again; Brave found by launcher alone; only Brave installed;
  entries of a browser that is not installed are still unblocked; nothing
  installed counts everything; unreadable Brave dir is "unknown".
- browser-gate: pause writes `brave-browser.desktop` with every `Exec=`
  through the guard and resume removes it; unknown and not-installed names
  are skipped; a list with nothing installed is refused naming the known
  browsers; close runs `pkill -TERM -x` firefox, brave, chrome (fake pkill
  that logs and signals nothing); `--keep` runs no pkill; self-heal refuses
  unknown, not-installed and path names; a v6 config.toml (explicit list
  without Brave) loads without being reset and its browsers pause and
  resume.
- TUI: default list is every known browser; the picker offers the
  installed known browsers with the listed ones ticked; CLI block/unblock
  writes and removes the Brave file; CLI status with and without Brave
  installed.


## Added on `dev` (v8): "Stop service now" crashed the desktop

Report: "Stop service now" in the TUI took down the whole Plasma Wayland
session (wtmp shows the session ending as a crash); the installed package
was v5.

### Root cause

`stop_service()` (unchanged from v5 to v7) first ran `stop_overlay_now()`:

1. read `~/.config/lct/overlay.pid`;
2. `kill -0 <pid>`: "a process with this id exists";
3. `kill <pid>`: SIGTERM.

The pid file was written by "Start service now" (the overlay started from
the terminal) and was removed only by a later stop. It survives logout,
reboot and a crash. Pids are reused, so after a new login that number can be
`kwin_wayland`, `plasmashell` or anything else of the user's. `kill -0` only
proves that *some* process has that id. SIGTERM to `kwin_wayland` ends the
compositor, and with it the whole session.

Two more things made it worse:

- `kill -0` and `kill` also accept a **thread id**. Thread ids share the pid
  space and are not listed in `/proc`, but signalling one reaches the whole
  process. So the pid file did not even need to match a process: it could
  hit any thread of the compositor or the shell, both of which run many
  threads.
- `stop_overlay_now()` then ran `pkill -x timer-overlay`, and
  `kill_leftover_daemons()` ran `pgrep -x lct -u $USER` + `kill -TERM` /
  `kill -KILL`. Both matched on the 15-character `comm` only, which any
  process can set for itself.

Evidence, both reproduced by hand with decoys the check itself spawned,
never a real session process:

- v7 binary, temp HOME, PATH with only `kill`, a copy of `sleep` named
  `kwin_wayland`, and `overlay.pid` holding its pid: "Stop service now" ->
  decoy **killed by SIGTERM**. Same setup with the v8 binary: still running.
- A multi-threaded decoy: one of its thread ids is not in `/proc`,
  `kill -0 <tid>` succeeds, and `kill <tid>` ends the **whole process**.

Also checked, and not a cause:

- `systemctl --user stop lct.service`: the unit has no `KillMode=` (default
  control-group), so systemd stops only processes in `lct.service`'s own
  cgroup (the daemon and what it spawned: sounds, speech, the browser-gate
  auto-resume sleeper). No unit `Requires=`/`BindsTo=` it; its
  `After=graphical-session.target` only orders start-up, and
  `WantedBy=default.target` only pulls it in. In a private
  `systemd --user` with a stand-in session unit, stopping `lct.service`
  changed the state of `lct.service` and `lct-overlay.service` and nothing
  else.
- The daemon on SIGTERM: Rust's default action, the process just ends. It
  has no signal handler and no exit path that locks, logs out or closes
  browsers. Locking happens only in its loop on expiry, break and early
  start.
- `browser-gate-lock.service` (`Before=graphical-session.target`,
  `WantedBy=graphical-session-pre.target`): a oneshot with no dependency on
  `lct.service`. Stopping `lct.service` does not touch it, and stopping it
  (`RemainAfterExit=yes`, no `ExecStop=`) runs nothing.

### Fix: systemd owns both processes, and LCT never signals a process

- The overlay is a systemd user unit, `lct-overlay.service`:
  `PartOf=lct.service graphical-session.target`,
  `WantedBy=lct.service xdg-desktop-autostart.target`,
  `ConditionEnvironment=WAYLAND_DISPLAY`. It starts and stops with the
  daemon and with the session. Without a Wayland session (SSH only) it is
  skipped, not failed.
- "Stop service now" is `systemctl --user stop lct.service
  lct-overlay.service` and nothing else. A daemon started by hand outside the
  unit is reported, not killed.
- "Start service now" writes both units (sibling binaries of this TUI),
  enables them, `systemctl --user start` both, and waits for the daemon's
  lock.
- "Is the daemon running" comes from the daemon's own `flock` on
  `~/.config/lct/lct.lock` (`lct_common::instance`). The kernel releases it
  when the process ends, so it cannot go stale and needs no pid. The menu
  status line shows `Service (running)` / `Service (stopped)` from it.
- Removed: `overlay.pid` (`Paths::overlay_pid`), `stop_overlay_now`,
  `process_is_running`, `kill_leftover_daemons`, `pgrep_own`, the overlay
  XDG autostart entry and the TUI's direct spawn of the overlay.
- Upgrade from v7 with no manual step: when the menu opens and finds
  `lct.service` without `lct-overlay.service`, it writes the units, stops
  the overlay v7 started from autostart through **its systemd unit**
  (`app-lct\x2doverlay@autostart.service`, generated by
  systemd-xdg-autostart-generator; systemd stops only its own cgroup), and
  deletes `~/.config/autostart/lct-overlay.desktop` and `overlay.pid`. A
  stale pid file is never read, only deleted.

### Every kill / pkill / pgrep / signal path (v8)

Searched: `kill`, `pkill`, `pgrep`, `signal`, `SIG`, `pidfd`, `.pid`,
`killall`, `Command::new` across all crates, tests and scripts.

| where | what | safe because |
|-------|------|--------------|
| TUI Stop service now | `systemctl --user stop lct.service lct-overlay.service` | systemd stops only the cgroups of its own two units; no pid or name from us |
| TUI Enable/disable overlay (off) | `systemctl --user disable --now lct-overlay.service` | same, one unit |
| TUI Set overlay position | `systemctl --user try-restart lct-overlay.service` | same; restarts only if running |
| TUI Enable/disable autostart (off) | `systemctl --user disable --now` each of the two units | same |
| TUI browser lock off | `systemctl --user disable --now browser-gate-lock.service` (unchanged) | oneshot, nothing running; no ExecStop |
| TUI v7 upgrade | `systemctl --user stop app-lct\x2doverlay@autostart.service` | only the unit systemd generated from our own autostart file; run only while that file exists |
| browser-gate closing paused browsers (`Gate::close`, default `procs::terminate_own`) | SIGTERM through `pidfd_send_signal` | `/proc` listing only (no thread ids); real **and** effective uid == ours; `Tgid == pid`; `comm` **and** the executable's file name both exactly the table's process name (`firefox`, `chromium`, `chrome`, `brave`); pidfd opened first and identity checked again through it, so a reused pid is never hit. Replaces `pkill -TERM -x <name>`, which matched `comm` alone and any uid it could signal |
| `lct` daemon | none | no signals, no kill; on SIGTERM it just ends |
| `timer-overlay` | none | ignores the window close request; no signals |
| Tests: `Child::kill()` in `daemon.rs`, `daemon_cli.rs`, `sudo_cli.rs`, `service_cli.rs`, `click_through.rs` | SIGKILL through the `Child` handle | only children the test itself spawned, by handle, never by pid or name |
| Tests: `procs` unit tests | `terminate_own` on unique names (`lct<tag><pid>`) | the name is unique to the test run; decoys are the test's own copies of `sleep` |

No `pkill`, `pgrep`, `killall` or `kill` program is run by any binary any
more, and no file holds a pid.

### Tests

- `lct_common::procs`: the named decoy of this user is closed with SIGTERM
  and a differently named one is not; a process that only renamed its
  `comm`, and a thread that carries the name inside another process, are
  never matched; empty, path and over-long names match nothing; a thread
  id passed as a pid is never signalled.
- `lct_common::instance`: the lock says running while held and stopped once
  dropped; a second daemon is refused; probing does not keep the lock.
- TUI `service_cli.rs` (pty, temp HOME, a logging stand-in `systemctl` on
  PATH, nothing reaches a real user manager): a v7 install with a stale
  `overlay.pid` holding the pid of a decoy `kwin_wayland`, next to decoys
  `plasmashell`, `timer-overlay`, `lct` and a real hand-started `lct`
  daemon. The menu moves the install to the v8 units, "Stop service now"
  runs exactly `systemctl --user stop lct.service lct-overlay.service`,
  reports the hand-started daemon, and **every process stays alive**. Start
  service installs both units with sibling binaries and runs only
  `systemctl` (enable, start).
- TUI unit tests: Stop service and Start service are the first two top-level
  entries and appear nowhere else (each action reachable exactly once); the
  Service submenu keeps only the autostart toggle; the unit texts
  (`PartOf=`, `WantedBy=`, condition, no `Requires=`/`BindsTo=`/`KillMode=`
  on the daemon); `ExecStart=` quoting (`%`, `$`, spaces, quotes); the status
  line says running or stopped.
- Manual, real systemd (not in the test suite): a private
  `systemd --user` in a delegated scope (own runtime dir, temp HOME) and a
  headless sway as the compositor. Start service makes both units active
  (`lct`, `timer-overlay` as their main pids); Stop service makes both
  inactive with both pids gone, while the sway compositor and decoys named
  `kwin_wayland`, `plasmashell`, `timer-overlay` and `lct` live on, and the
  v7 files are gone. Without `WAYLAND_DISPLAY` the overlay unit is skipped
  (condition) and the TUI says so.

### Known limit

The overlay comes up at login through `xdg-desktop-autostart.target`, which
Plasma 6 starts in its default systemd-managed session. A Plasma session
started without systemd (`systemdBoot=false`) never starts that target, so
there the overlay appears only once "Start service now" is run from inside
the session.

