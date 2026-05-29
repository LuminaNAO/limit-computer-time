# Research: Locking the Screen (KDE Plasma / Wayland)

Goal:
- Find a reliable, non-interactive way to lock the session (screen lock) from the terminal on KDE Plasma under Wayland.

Environment:
- Desktop: KDE Plasma
- Session type: Wayland (likely; confirmed via loginctl and Plasma services)
- Tools available:
  - loginctl
  - qdbus / qdbus6
  - plasmashell running

Working method (confirmed):

- Use KDE’s ScreenSaver D-Bus interface to lock the session.

Command:
- qdbus6 org.freedesktop.ScreenSaver /ScreenSaver org.freedesktop.ScreenSaver.Lock

Notes:
- This:
  - Triggers the lock screen.
  - Does not log out or kill sessions.
  - Works under Wayland on KDE Plasma.
- Verified: executed successfully and locked the screen as expected.

Alternative methods (not used, but relevant):

- loginctl lock-session
  - Generic systemd-logind method.
  - Often works, but behavior can vary (sometimes locks all sessions, sometimes unreliable depending on config).

- DE-specific tools:
  - GNOME: gnome-screensaver-command -l
  - Hyprland: hyprlock
  - Sway: swaylock
  - Not applicable here; we’re on KDE Plasma.

Conclusion:
- Primary lock command for this system:
  - qdbus6 org.freedesktop.ScreenSaver /ScreenSaver org.freedesktop.ScreenSaver.Lock
