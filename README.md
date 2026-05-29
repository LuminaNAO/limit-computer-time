# Limit Computer Time (LCT)

A daily-use timer that limits how long a user can spend at their desktop. When time runs out, the desktop locks. Timer pauses while the session is locked or the system is suspended.

---

## 1. Overview

| Aspect | Detail |
|---|---|
| **Target** | Linux, KDE Plasma on Wayland (K COS) |
| **Language** | Rust |
| **Runtime** | Per-user systemd service (`--user`) |
| **Install** | Interactive TUI, SSH-compatible |
| **License** | TBD |

### Goals

- Give a configurable daily time budget (e.g., 5 hours).
- Pause counting when the desktop is locked or the system is suspended/locked.
- Lock the desktop when the budget expires.
- Show a minimal countdown overlay in the top-right corner, always on top, even over fullscreen games.
- Provide audio cues at each remaining hour, then at 30 min, 15 min, 5 min.
- Be installable and configurable entirely via TUI over SSH.

### Non-goals (initial scope)

- No admin override or emergency unlock.
- No GUI configuration tool.
- No X11 support.
- No multi-user shared budget (each user gets their own, but initial focus is single-user).

---

## 2. Architecture

```
┌─────────────────────────────────────────────┐
│  LCT User Service (systemd --user)          │
│                                             │
│  ┌──────────┐  ┌──────────┐  ┌───────────┐ │
│  │ Timer    │  │ Overlay  │  │ Audio     │ │
│  │ Engine   │  │ Renderer │  │ Cue       │ │
│  │          │  │          │  │ Engine    │ │
│  └────┬─────┘  └────┬─────┘  └─────┬─────┘ │
│       │              │              │        │
│  ┌────▼──────────────▼──────────────▼─────┐ │
│  │  Session Monitor                       │ │
│  │  (lock state, suspend, login)          │ │
│  └────────────────────────────────────────┘ │
└─────────────────────────────────────────────┘
```

### Components

#### 2.1. Timer Engine

- Tracks remaining time as a monotonic counter.
- Pauses/resumes based on session lock state and system suspend/resume.
- Resets at midnight (system timezone) with a fresh daily allocation.
- Persists remaining time to disk on pause/lock so it survives suspend and reboot.

#### 2.2. Overlay Renderer

- Renders a minimal clock timer in the top-right corner.
- Always-on-top, borderless, transparent background.
- Must render over fullscreen Wayland compositors and games.
- Minimal GPU/CPU cost when not actively updating.

#### 2.3. Audio Cue Engine

- Speaks remaining time at each hour boundary (e.g., "4 hours remaining").
- At 30 min: "half an hour remaining".
- At 15 min: "15 minutes remaining".
- At 5 min: "5 minutes remaining" + starts alarm beep.
- Alarm beep continues until timer expires and desktop locks.

#### 2.4. Session Monitor

- Detects desktop lock/unlock state.
- Detects system suspend/resume via logind.
- Pauses timer on lock/suspend, resumes on unlock/resume.
- Triggers desktop lock when timer reaches zero.

---

## 3. Configuration

### 3.1. Daily Time Allocation

Set during interactive TUI install. Stored per-user in `~/.config/lct/config.toml`.

```toml
[time]
daily_hours = 5
daily_minutes = 0

[reset]
# Midnight in system timezone
mode = "midnight"
```

### 3.2. Config File Location

```
~/.config/lct/config.toml
~/.config/lct/state.json          # persisted remaining time
~/.config/lct/last-reset.date     # last midnight reset date
```

---

## 4. Service

### 4.1. User Service

Installed as `~/.config/systemd/user/lct.service`:

```ini
[Unit]
Description=Limit Computer Time
After=graphical-session.target

[Service]
ExecStart=%h/.local/bin/lct
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

Started via `systemctl --user enable --now lct`.

### 4.2. Lifecycle

- Starts on user login (graphical session).
- Pauses timer when session locks.
- Resumes when session unlocks.
- Locks desktop when timer expires.
- Resets timer at midnight (system timezone).
- Stops on user logout.

---

## 5. Locking

### 5.1. Desktop Lock

When timer reaches zero, LCT invokes the session locker:

```bash
loginctl lock-session
```

This triggers the KDE Plasma lock screen. No auto-unlock — user must log in the next day, at which point the timer resets.

### 5.2. Lock Detection

Monitor session lock state via:

- **logind D-Bus**: `org.freedesktop.login1.Session.Lock` / `Unlock` signals.
- **KDE ScreenSaver D-Bus**: `org.kde.screensaver` (if available).

Fallback: poll `loginctl session-status` at 1-second intervals.

---

## 6. Overlay

### 6.1. Rendering Approach

Wayland does not allow clients to render above fullscreen surfaces by default. Options:

1. **Layer-shell protocol** (if compositor supports it) — request top-layer, above fullscreen. KDE Plasma supports this via `wlroots`-compatible protocols.
2. **KDE Plasma global shortcut/notification** — use KDE's notification system for persistent overlay.
3. **Compositor integration** — request a dedicated overlay layer from KWin via `org.kde.KWin` D-Bus.

**Preferred approach:** Layer-shell via `wlr-layer-shell-unstable-v1` if available, falling back to a borderless always-on-top XdgToplevel with KDE-specific hints.

### 6.2. Visual Design

- Top-right corner, ~120×40 pixels.
- Semi-transparent dark background.
- Monospace font showing `HH:MM:SS` remaining.
- Color changes as time runs low:
  - Green: > 2 hours
  - Yellow: 1–2 hours
  - Orange: 30 min – 1 hour
  - Red: < 30 min
  - Flashing red: < 5 min

### 6.3. Performance

- Render only on second boundary (no continuous redraw).
- Use GPU-accelerated rendering (wgpu or similar) for minimal CPU cost.
- No impact on fullscreen game FPS.

---

## 7. Audio Cues

### 7.1. TTS Engine

Use **espeak-ng** via `espeak-rs` crate. Lightweight, no dependencies, works over SSH (audio routed via PulseAudio/PipeWire).

Fallback: **Speech Dispatcher** (`speechd`) if espeak-ng is unavailable.

### 7.2. Cue Schedule

| Remaining Time | Cue | Type |
|---|---|---|
| Each hour (4h, 3h, 2h, 1h) | "{N} hours remaining" | TTS |
| 30 minutes | "Half an hour remaining" | TTS |
| 15 minutes | "15 minutes remaining" | TTS |
| 5 minutes | "5 minutes remaining" | TTS + Alarm beep |
| 0 | Lock desktop | — |

### 7.3. Alarm Beep

At 5 minutes remaining, start a periodic beep (e.g., 1-second on, 1-second off) using ALSA or PulseAudio. Continue until desktop locks.

---

## 8. Installation

### 8.1. Interactive TUI

```
$ lct-install

Welcome to Limit Computer Time
================================

What is your daily time allocation?
  Hours: [5]
  Minutes: [0]

Reset mode: midnight (system timezone)

Install user service? [Y/n] Y

Installing...
  ✓ Binary to ~/.local/bin/lct
  ✓ Config to ~/.config/lct/config.toml
  ✓ Service to ~/.config/systemd/user/lct.service
  ✓ Enabled and started

Done. Your daily limit is 5 hours 0 minutes.
Timer resets at midnight.
```

SSH-compatible: no graphical dependencies, pure TUI (ratatui or dialog).

---

## 9. Development Phases

### Phase 1: Locking (MVP)

**Goal:** Prove the service can lock the desktop and detect lock/unlock state.

- [ ] Rust binary skeleton with systemd user service.
- [ ] Session monitor: detect lock/unlock via logind D-Bus.
- [ ] Trigger `loginctl lock-session` on timer expiry (hardcoded 1-minute test).
- [ ] Persist state to disk on lock.
- [ ] Verify pause/resume on lock/unlock cycle.

**Deliverable:** A service that locks the desktop after a fixed duration and pauses while locked.

### Phase 2: Overlay

**Goal:** Render the countdown timer overlay.

- [ ] Wayland client with layer-shell support.
- [ ] Top-right overlay with HH:MM:SS countdown.
- [ ] Color transitions based on remaining time.
- [ ] Render every second, GPU-accelerated.
- [ ] Test over fullscreen game (no FPS impact).

**Deliverable:** Visible countdown overlay that renders above all content.

### Phase 3: Timer Behavior

**Goal:** Full timer with pause/resume and midnight reset.

- [ ] Configurable daily allocation from config file.
- [ ] Pause timer on lock/suspend, resume on unlock/resume.
- [ ] Midnight reset (system timezone).
- [ ] Persist remaining time across suspend/reboot.
- [ ] Interactive TUI installer.

**Deliverable:** Complete timer with all pause/resume/reset logic.

### Phase 4: Audio Cues

**Goal:** Audio reminders and alarm.

- [ ] espeak-ng integration via `espeak-rs`.
- [ ] Hourly TTS cues.
- [ ] 30 min, 15 min, 5 min cues.
- [ ] Alarm beep at 5 minutes.
- [ ] Audio routing via PulseAudio/PipeWire.

**Deliverable:** Full audio cue system with alarm.

---

## 10. Dependencies

| Crate | Purpose |
|---|---|
| `zbus` | D-Bus communication (logind, KDE) |
| `wayland-client` + `wayland-protocols` | Wayland display |
| `wgpu` | GPU-accelerated overlay rendering |
| `espeak-rs` | TTS engine |
| `ratatui` | TUI installer |
| `tokio` | Async runtime |
| `serde` + `toml` | Config persistence |
| `chrono` | Timezone-aware midnight reset |

---

## 11. Open Questions

1. **Layer-shell support in KDE Plasma** — need to verify KWin's support for `wlr-layer-shell-unstable-v1` or equivalent overlay protocol.
2. **Suspend detection** — logind D-Bus `PrepareForSleep` signals vs. systemd-inhibit.
3. **Multi-user** — each user runs their own `lct` service; no cross-user coordination needed initially.

---

## 12. Milestones

| Phase | Target | Status |
|---|---|---|
| Phase 1: Locking | TBD | Planned |
| Phase 2: Overlay | TBD | Planned |
| Phase 3: Timer | TBD | Planned |
| Phase 4: Audio | TBD | Planned |

---

*Written 2026-05-28 for Manu.*
