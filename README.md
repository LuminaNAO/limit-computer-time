# Limit Computer Time (LCT)

> **⚠️ This GitHub repository is a read-only mirror.** The primary repository is on [Codeberg](https://codeberg.org/LuminaNAO/limit-computer-time). Please raise issues and submit pull requests there — submissions to this GitHub mirror will be ignored.

A daily-use timer for KDE Plasma on Wayland. LCT tracks a per-user daily desktop time budget, shows a small always-on-top countdown overlay, pauses while the screen is locked or the machine is suspended, and locks the desktop when time runs out.

When the expired timer locks the screen, unlocking gives the user a configurable grace period, 5 seconds by default, before LCT locks the screen again. The budget resets at local midnight.

License: AGPL-3.0-or-later.

## Components

- `lct`: the user service daemon. Owns the timer, state persistence, lock detection, audio cues, and relock grace policy.
- `timer-overlay`: a GTK layer-shell overlay that reads daemon state from disk and renders the countdown.
- `limit-computer-time-tui`: an SSH-friendly terminal configurator and installer for the per-user systemd units (daemon and overlay), optional KDE lock-screen timer integration, the browser pause gate, the parent password and the YouTube block.
- `browser-gate`: pauses and resumes web browsers for a restricted account by rewriting user-level `.desktop` launchers (no root). Driven from the TUI and, when configured, automatically by the daemon.
- `lct-common`: library shared by the three binaries above (config and state files, password, known browsers, YouTube policies, lock/sound/speech helpers).

## Build

System packages needed on Arch/CachyOS:

```bash
sudo pacman -S rust gtk3 gtk-layer-shell
```

Runtime packages (LCT degrades gracefully without the optional ones):

- `qt6-tools` (`qdbus6`): KDE Plasma screen lock and lock detection (required)
- `pipewire` (`pw-play`) or `libpulse` (`paplay`): alarm sound playback
- `libcanberra` (`canberra-gtk-play`): alarm sound fallback
- `espeak-ng` or `speech-dispatcher` (`spd-say`): spoken time-remaining alerts
- `zenity`: notice shown when a paused browser is clicked
- `systemd` (`loginctl`): lock fallback and lock detection fallback

The overlay currently targets the installed GTK3 layer-shell stack (`gtk-layer-shell`). When CachyOS ships GTK4 layer-shell by default, the overlay can move to `gtk4-layer-shell`.

```bash
cargo build --workspace --release
```

For local development:

```bash
cargo check --workspace
cargo test -p lct -p lct-common -p limit-computer-time-tui -p browser-gate
cargo run -p limit-computer-time-tui
```

`limit-computer-time-tui/tests/daemon_cli.rs` starts the real `lct` daemon in
a temporary HOME with an empty `PATH` (so it cannot lock or query the
session) and drives `--break`, `--cancel-break`, `--add-minutes`,
`--reset-today` and `--status` against it. It needs the `lct` binary, which
the command above builds.

`limit-computer-time-tui/tests/service_cli.rs` drives "Stop service now" and
"Start service now" on a pseudo-terminal with a logging stand-in for
`systemctl`, a stale v7 `overlay.pid` and decoy processes named like session
processes, and checks that nothing is signalled.

`limit-computer-time-tui/tests/sudo_cli.rs` checks the root-needing YouTube
block from the menu and the command line on a pseudo-terminal, with a fake
sudo and a read-only temp policy root (see [Managing over SSH](#managing-over-ssh)).

`timer-overlay` needs `gtk-layer-shell` to build; the other crates do not.

The overlay's click-through test runs the real overlay in a private headless
sway, so it needs `sway`, `swaymsg` and `grim` and is ignored by default:

```bash
cargo test -p timer-overlay --test click_through -- --ignored --test-threads=1
```

It touches nothing outside its temp directory and does not need a desktop
session.

## Parent password

A parent password stops a child from loosening the limits through the LCT
tools. It is stored in plain text in `~/.config/lct/password` (mode 0600):
there is no hashing or encryption, because the aim is to stop a young child
at a terminal, not an attacker.

```bash
limit-computer-time-tui --set-password     # set, or change (asks for the current one first)
limit-computer-time-tui --unset-password   # remove (asks for the current one first)
```

With no password set, everything works as before. With a password set:

- the TUI asks for it before showing any menu (hidden input, 3 tries, exit
  code 1 when wrong);
- these commands ask for it: `browser-gate on` / `enable` / `allow`,
  `browser-gate toggle`, `browser-gate off N` while browsers are already
  paused (a timed pause would replace a longer one), and
  `limit-computer-time-tui --unblock-youtube`;
- read-only and tightening commands stay open: `browser-gate status`,
  `browser-gate off`, `browser-gate test`, `--youtube-status`,
  `--block-youtube`.

- `--cancel-break`, `--add-minutes N` and `--reset-today` ask for it
  (see [Today's time from the command line](#todays-time-from-the-command-line)).
  The daemon checks the password again before applying them, so a request
  file written by hand does not get round it.

Everything else that loosens limits (budget, breaks, stint, grace, service
stop/uninstall, browser lock settings, password change) is in the TUI menu,
which is behind the password as a whole.

For scripts and agents, pass the password without a prompt:

```bash
limit-computer-time-tui --password 'pw' --unblock-youtube
LCT_PASSWORD='pw' browser-gate on
limit-computer-time-tui --set-password --password 'old' --new-password 'new'
LCT_PASSWORD='old' LCT_NEW_PASSWORD='new' limit-computer-time-tui --set-password
```

A password given by flag or environment is checked once, with no retry.
Under `sudo`, the password file of the user who ran `sudo` is used. Setting
the password never needs root; if an earlier run under `sudo` left
`~/.config/lct` owned by root, the TUI says how to give it back
(`sudo chown -R "$USER": ~/.config/lct`) rather than using sudo for it.

The files live in the child's own home, so a child who knows how to edit or
delete them, or stop the user service, can still get around LCT.

## TUI menu

`limit-computer-time-tui` opens the menu (after the password, if one is set).
A status line above the menu shows whether the service is running or stopped,
the time left today, whether a break is running and whether browsers are
paused. Groups open a submenu; `Back` (or
Esc) returns to the menu above, `Exit` leaves. Type to filter the entries.

```text
Stop service now
Start service now
Have a break now
Cancel break
Limits >                 Set daily time budget, Add extra time today,
                         Reset today's usage, Set earliest start time
Unlock grace period and maximum stint settings >
                         Set expired unlock grace period, Enable/disable
                         declining grace, Set declining grace limits,
                         Enable/disable maximum stint mode, Set maximum
                         stint and minimum break
Browsers >               Pause browsers now, Pause browsers for N minutes,
                         Enable browsers now, Enable/disable browser lock,
                         Set browser lock behaviour, Set browser list,
                         Block/unblock YouTube
Overlay and sound >      Set overlay position, Enable/disable overlay,
                         Enable/disable audio cues, Install/update lock
                         screen timer, Remove lock screen timer
Tests >                  Test time alert now, Test alarm now, Test lock now
Service >                Enable/disable autostart service
Password >               Set/change password, Remove password
Exit
```

- **Stop service now** runs `systemctl --user stop lct.service
  lct-overlay.service`: systemd stops the daemon and the overlay and nothing
  else. LCT never signals a process itself. A daemon started by hand outside
  the service is reported, not stopped. Autostart stays as it is, so the
  service comes back at the next login.
- **Start service now** installs the units if needed and starts the daemon
  and, when enabled, the overlay.
- **Cancel break** ends a running break, a manual one or a forced
  maximum-stint break, and starts a fresh stint, so the next forced break is
  a full stint away. With no break running it says so and changes nothing.
- **Add extra time today** adds minutes to today only; the configured daily
  budget stays as it is. If today's time had already run out, the extra time
  ends the lock until it is used up. Extra time is gone at midnight. A
  budget change later in the day keeps it on top of the new budget.
- **Reset today's usage** (asks to confirm) sets today's used time back to 0:
  the full daily budget is available again, extra time is dropped and the
  expired and declining-grace state is cleared. A running break is left
  alone; use Cancel break for that.

These three, and Have a break now, are applied by the running `lct` daemon,
which is the only program that writes `state.json`. The overlay and the lock
screen timer read that file every second, so they show the new time within a
second or two. If the daemon is not running, nothing changes and the TUI says
so.

## Today's time from the command line

The same actions without the menu, for scripts and agents:

```bash
limit-computer-time-tui --status                 # one line; add --json for JSON
limit-computer-time-tui --break 15               # break now (no password)
limit-computer-time-tui --cancel-break           # password
limit-computer-time-tui --add-minutes 30         # password; today only
limit-computer-time-tui --reset-today            # password
LCT_PASSWORD='pw' limit-computer-time-tui --add-minutes 30 --json
```

The password comes from `--password`, `LCT_PASSWORD`, or a hidden prompt,
as for the other gated commands. `--json` prints the daemon's answer as
`{"id":…,"applied":true|false,"message":…}`. Exit codes: 0 done, 2 the
daemon declined (for example no break is running, or extra time is already
at its 24h cap), 1 error (wrong password, daemon not running or not
answering, bad argument).

How it works: the TUI writes one request file into
`~/.config/lct/requests/` (mode 0600) and waits up to 5 seconds for the
daemon's answer in `state.json`. A request the daemon has not taken by then
is withdrawn. The daemon ignores requests older than a minute or made on an
earlier day, so "add 30 minutes" cannot carry over to tomorrow.

## Block YouTube

```bash
limit-computer-time-tui --block-youtube      # asks for the sudo password
limit-computer-time-tui --unblock-youtube    # asks for the parent password, then sudo
limit-computer-time-tui --youtube-status
```

The TUI menu has the same toggle (`Browsers > Block/unblock YouTube`). The
block uses system browser policies:

- Firefox: `WebsiteFilter.Block` in `/etc/firefox/policies/policies.json`
- Chromium: `URLBlocklist` in `/etc/chromium/policies/managed/`
- Google Chrome: `URLBlocklist` in `/etc/opt/chrome/policies/managed/`
- Brave: `URLBlocklist` in `/etc/brave/policies/managed/`

It covers youtube.com and its subdomains (www, m, music), youtu.be and
youtube-nocookie.com. Existing policy files are merged into, not
overwritten: in a Chromium-style directory the entries go into the file that
already has a `URLBlocklist`, otherwise into `lct-youtube.json`. Unblocking
removes only these entries and deletes files and keys that become empty.
Restart open browsers to apply a change.

Block and unblock write all four locations, whether the browser is
installed or not, so a browser installed later starts out blocked. The
status only counts browsers that are installed (a menu entry in
`/usr/share/applications` or a program in `/usr/bin`), so a browser that is
not there never leaves it "partly blocked":

- **blocked**: every installed browser has the block;
- **not blocked**: no location has any of it, installed or not;
- **partly blocked**: anything else, for example a Brave policy file
  removed by hand. Run block again.

Writing to `/etc` needs root, and this is the only thing in LCT that does.
Run the commands as the normal user; they ask for root themselves (see
[Managing over SSH](#managing-over-ssh)). When already root, or when the
policy directories are writable (an admin gave them to this account), no
sudo is used. A command that would change nothing ("already blocked") does
not ask for sudo either.

## Managing over SSH

Everything works from a plain terminal, so a parent can manage a child's
machine over SSH. No graphical prompt is ever shown.

```bash
ssh -t <user>@<host> limit-computer-time-tui                   # the menu
ssh -t <user>@<host> limit-computer-time-tui --block-youtube   # one command
```

Run LCT as the account whose limits you are setting, not as root: the
service, overlay, browser launchers and lock screen timer are that
account's own files and user services and need no root. Starting the menu
with `sudo` would put those settings into root's account instead; the menu
warns when it is run that way.

Only the YouTube block writes outside the home directory. For it, the TUI:

1. checks whether it can write the policy files at all (already root, or
   the directories are writable); if so it just does it;
2. otherwise says so, and before asking "Block YouTube?" makes sure sudo
   works: a still-valid sudo ticket is reused (`sudo -n true`), else
   `sudo -v` asks for the sudo password once, on the terminal. The menu
   label reads `Block/unblock YouTube (needs sudo)` in that case;
3. runs only that one step as root, as `sudo -- <this program> <internal
   flag>`; the rest of the TUI keeps running as the normal user;
4. reads the policy files back and shows the real state ("YouTube is now
   blocked").

sudo asks for its own password on the terminal; LCT never sees, stores or
logs it. One prompt per session is enough while sudo's ticket is valid
(sudo's `timestamp_timeout`, 5 minutes by default). For an unblock the
parent password is checked first, then sent to the root step on its
standard input (never on the command line or in the environment), and the
root step checks it again against the same password file, so going through
sudo does not get round it. The account used must be allowed to use sudo.

When it cannot get root, nothing changes, the reason stays on screen until
Enter (in the menu), and it says what to run instead:

- no terminal (piped input, a script, `ssh` without `-t`): run it from a
  terminal (`ssh -t`), or as root: `sudo limit-computer-time-tui --block-youtube`;
- wrong sudo password three times, or the account is not in sudoers (sudo
  prints which): try again, or use an account that may use sudo.

For tests only: `LCT_POLICY_ROOT=/some/dir` puts the policy files under that
directory instead of `/`, and `LCT_SUDO=/path/to/stand-in` replaces sudo.
`LCT_SUDO` is ignored unless `LCT_POLICY_ROOT` is set too, and with
`LCT_POLICY_ROOT` set the real sudo is never used (it would drop the
setting and write to `/etc`). `limit-computer-time-tui/tests/sudo_cli.rs`
drives the menu and the commands on a pseudo-terminal with the stand-in
`tests/fake-sudo.sh`; nothing runs the real sudo or touches `/etc`.

## Browser pause gate

LCT can pause web browsers instead of only locking the screen. This is aimed at a
child's account: when time runs out, the browser icons stop launching rather than
the whole desktop locking (or in addition to it).

`browser-gate` rewrites each browser's user-level `.desktop` override in
`~/.local/share/applications/` so every normal launch path — menu click, taskbar
pin, desktop icon, link in Discord — runs through a small guard. While paused the
entries stay visible but read `Firefox (paused)`, and clicking one shows a short
notice with the remaining time instead of launching. No root is needed, and
package upgrades cannot undo the overrides because they are user files.

```bash
browser-gate status          # current state
browser-gate off             # pause until resumed
browser-gate off 45          # pause 45 minutes, auto-resume
browser-gate off --keep      # pause, leave already-open browsers alone
browser-gate off --browser firefox --browser brave-browser
browser-gate on              # resume (password, if set)
browser-gate toggle          # (password, if set)
browser-gate test            # preview the notice a child sees
```

Without `--browser`, the browser list is `[browsers].names` from
`~/.config/lct/config.toml` (default: every supported browser). Browsers that
are not installed are skipped. State and log live in
`~/.config/browser-gate/`. Closing running browsers sends a graceful `TERM`,
so sessions are kept, and only to this user's processes whose name and
executable are exactly the browser's process name (never a thread, never a
process that only renamed itself).

### Supported browsers

LCT supports these browsers, named by their `.desktop` name in
`/usr/share/applications`. One table in `lct-common` (`browsers::KNOWN`)
gives each one's paused launcher, the process that is closed, the program
started when a stale launcher is clicked, and the YouTube policy location:

| browser | name | closes process | starts | YouTube policy |
|---------|------|----------------|--------|----------------|
| Firefox | `firefox` | `firefox` | `/usr/bin/firefox` | `/etc/firefox/policies/policies.json` |
| Chromium | `chromium` | `chromium` | `/usr/bin/chromium` | `/etc/chromium/policies/managed/` |
| Google Chrome | `google-chrome` | `chrome` | `/usr/bin/google-chrome-stable` | `/etc/opt/chrome/policies/managed/` |
| Brave | `brave-browser` | `brave` | `/usr/bin/brave` | `/etc/brave/policies/managed/` |

Other names in the list are skipped. Adding a browser means adding a row to
that table.

### Browser config

```toml
[browsers]
enabled = true
mode = "off"                 # off | on_expiry | disabled
names = ["firefox", "chromium", "google-chrome", "brave-browser"]
relock_temp_minutes = 0      # resume N minutes after expiry; 0 = stay paused
pause_on_break = true        # pause during maximum-stint / manual breaks
quick_minutes = 5            # last value used for "Pause browsers for N minutes"
```

Modes:

- `off` — browsers are paused at every login and stay paused until a parent runs
  `Enable browsers now` / `browser-gate on`. The TUI installs a login-time user
  unit (`browser-gate-lock.service`) ordered before the Plasma session so the
  paused launchers are in place before the app menu is read.
- `on_expiry` — the daemon pauses browsers when the daily timer expires and
  resumes them at the next reset; with `relock_temp_minutes > 0` it resumes that
  many minutes after expiry instead. Breaks pause browsers when `pause_on_break`
  is on.
- `disabled` — no automatic action; browsers are only paused by hand from the TUI.

Overrides written by the gate are marked with a comment header and anything the
user had there before is backed up to `*.browser-gate-backup` and restored on
resume.

To choose the browsers, open `Browsers > Set browser list` in the TUI. It
shows the supported browsers installed on this machine, with the ones in
the list ticked: space ticks or unticks (for example Brave), Enter saves.
Or edit `names` in `config.toml` (for Brave: `"brave-browser"`). Without a
`names` key, every supported browser is in the list.

## Configuration

The TUI writes `~/.config/lct/config.toml`.

```toml
version = 1

[time]
daily_hours = 5
daily_minutes = 0
# earliest_start = "08:00"   # optional; before this time the machine is on break

[reset]
mode = "midnight"

[overlay]
enabled = true
position = "bottom-right"

[audio]
enabled = true

[lock]
grace_seconds = 5
decline_enabled = false
min_grace_seconds = 2
recovery_seconds = 60

[stint]
enabled = false
max_stint_minutes = 120
min_break_minutes = 60

[browsers]
enabled = false
mode = "off"
names = ["firefox", "chromium", "google-chrome", "brave-browser"]
relock_temp_minutes = 0
pause_on_break = true
quick_minutes = 5
```

Config and state files are version-tolerant: a file written by an older release loads cleanly (missing keys fall back to defaults), unknown keys from a newer release are ignored, and the daemon moves a config that does not parse to `config.toml.bak` and starts from defaults rather than crashing. On startup the daemon stamps the current `version` and rewrites the file so newly added sections appear after an upgrade. Config, state and request files are written to a temporary file and renamed into place, so a reader never sees half a file.

Changing the daily budget during the day keeps the time already used: lowering 5h to 4h after 3h of use leaves 1h.

### Earliest start

With `time.earliest_start = "HH:MM"`, the time before that point each day is treated as a break: every unlock gets the relock grace and then the screen locks again, until the start time. The overlay shows the countdown to the start time.

### Declining grace

Declining grace (`lock.decline_enabled`, off by default) makes the relock grace shrink when it is repeatedly fought and recover when it is respected. Starting from `grace_seconds` (the maximum), each time the screen relocks and you unlock again *within* the current grace window, the next grace is halved — `30 → 15 → 7.5 …` — down to a floor of `min_grace_seconds`. If instead you leave the screen locked for `recovery_seconds`, the grace steps back up one bracket (`7.5 → 15`), one bracket per continuous absence. The level resets at midnight and whenever a fresh enforcement period (daily expiry or a stint break) begins.

### Maximum stint mode

Maximum stint mode is an optional limit on *continuous* desktop time, independent of the daily budget. When enabled, LCT counts the current stint while the screen is unlocked. When the stint reaches `max_stint_minutes` (2 hours by default), LCT locks the screen and enforces a break: every unlock during the break gets the usual grace period and then relocks, until `min_break_minutes` (1 hour by default) of away time has accumulated. Staying away long enough on your own — a voluntary lock — also satisfies the break and resets the stint, so you are not forced to lock again if you have already taken a long enough break. Suspend time counts toward a break. The stint resets at local midnight along with the daily budget. Enable and tune it from the TUI.

Runtime state is persisted in `~/.config/lct/state.json`. The daemon rewrites this state once per second so the overlay can render without owning policy. It is the only writer of that file: `extra_seconds` there is today's extra time, and `requests_done` holds the answers to the latest requests.

The TUI's `Have a break now` action (and `--break N`) sends a break request through `~/.config/lct/requests/`. The daemon takes the request, locks the screen, and enforces the requested break duration using the same relock grace policy as automatic stint breaks.

## Service

The TUI installs two systemd user units. systemd owns both processes: Stop
service is `systemctl --user stop` of these two units, and LCT never finds a
process by pid file or name to signal it.

`~/.config/systemd/user/lct.service`, the daemon:

```ini
[Unit]
Description=Limit Computer Time
After=graphical-session.target

[Service]
ExecStart=/usr/bin/lct
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

`~/.config/systemd/user/lct-overlay.service`, the countdown overlay:

```ini
[Unit]
Description=Limit Computer Time countdown overlay
PartOf=lct.service graphical-session.target
After=lct.service graphical-session.target xdg-desktop-autostart.target
ConditionEnvironment=WAYLAND_DISPLAY

[Service]
ExecStart=/usr/bin/timer-overlay --state-file /home/<user>/.config/lct/state.json --position bottom-right
Restart=on-failure
RestartSec=5

[Install]
WantedBy=lct.service xdg-desktop-autostart.target
```

The overlay starts with the daemon and with the graphical session, and stops
with either (`PartOf=`). It needs the compositor's `WAYLAND_DISPLAY`, which
Plasma passes to the user manager at login; when only SSH is logged in the
unit is skipped and the TUI says the overlay comes with the next graphical
login. No other unit depends on `lct.service`, so stopping it touches nothing
else of the session. Enabling or disabling the overlay enables or disables
its unit.

An install from v7 or earlier is updated the first time the v8 menu opens:
the units are written, the old `~/.config/autostart/lct-overlay.desktop` and
`~/.config/lct/overlay.pid` are removed, and an overlay started from that
autostart entry is stopped through its systemd unit.

Enable and start the daemon through the TUI, or manually:

```bash
systemctl --user daemon-reload
systemctl --user enable --now lct.service
```

`lct` and `timer-overlay` must be available either as sibling binaries in the same directory or through `PATH`. If installed through the TUI from a release build, the generated units use the sibling binaries from that build directory.

## Runtime Behavior

- Starts on user login through the user systemd service.
- Resets the daily budget at local midnight; extra time added for the day ends then too.
- Counts down only while the screen is unlocked.
- Treats long loop gaps as suspend/resume and does not charge the suspended time.
- Persists remaining time to `state.json`.
- Shows a layer-shell overlay when enabled, through `lct-overlay.service`.
- Announces remaining time at each hour boundary, 30 minutes, 15 minutes, and 5 minutes when audio is enabled.
- Plays an alarm cue every 10 seconds while 5 minutes or less are left (it stops if a parent adds time). LCT first tries installed KDE/Freedesktop sound files through `pw-play` or `paplay`, then falls back to `canberra-gtk-play` sound events.
- The TUI has separate `Test time alert now` and `Test alarm now` actions so speech and alarm playback can be checked independently.
- Locks the desktop at zero using KDE ScreenSaver D-Bus, with `loginctl lock-session` as fallback.
- After expiration, every unlock starts `lock.grace_seconds`; when it reaches zero, LCT locks again.
- With `lock.decline_enabled`, the grace halves toward `lock.min_grace_seconds` each time it is unlocked quickly, and recovers one bracket per `lock.recovery_seconds` of continuous locked time.
- When maximum stint mode is enabled, locks the desktop after `stint.max_stint_minutes` of continuous use and enforces a break of at least `stint.min_break_minutes` (relocking on early unlock) before the stint resets.
- The TUI can start an immediate manual break for a chosen number of minutes, even when maximum stint mode is disabled.

## Locking

Primary KDE Plasma lock command:

```bash
qdbus6 org.freedesktop.ScreenSaver /ScreenSaver org.freedesktop.ScreenSaver.Lock
```

Lock state detection uses:

```bash
qdbus6 org.freedesktop.ScreenSaver /ScreenSaver org.freedesktop.ScreenSaver.GetActive
```

`qdbus` is tried if `qdbus6` is unavailable. If KDE's ScreenSaver query is not available, LCT falls back to `loginctl show-session "$XDG_SESSION_ID" -p LockedHint --value`.

## Overlay

The overlay is display-only and click-through: every click and scroll on it
goes to the window underneath, in every position, also after the countdown
text changes width and after the overlay is re-created (for example when a
monitor is added or removed). It never takes keyboard focus. It accepts:

```bash
timer-overlay --state-file ~/.config/lct/state.json --position bottom-right
```

Supported positions:

- `top-right`
- `top-left`
- `bottom-right`
- `bottom-left`

The overlay can still run standalone for visual testing:

```bash
timer-overlay --mode countdown --duration 300 --position bottom-right
```

## KDE Lock Screen Timer

Normal Wayland clients cannot draw over KDE's lock screen. The clean integration path is a KDE lock-screen QML component, installed through the TUI with `Install/update lock screen timer`.

The installer:

- copies Plasma's desktop shell package from `/usr/share/plasma/shells/org.kde.plasma.desktop` into `~/.local/share/plasma/shells/org.kde.plasma.desktop`
- adds `LctTimer.qml` to the copied lock-screen QML
- injects the timer into the copied `contents/lockscreen/LockScreenUi.qml`
- removes the older generated look-and-feel package if it exists

This does not modify files under `/usr/share`. Use `Remove lock screen timer` in the TUI to delete the generated shell override. If Plasma has cached the shell package, log out and back in once after installing or removing it.
