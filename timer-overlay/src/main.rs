use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use glib::{self, ControlFlow, Propagation};
use gtk::gdk;
use gtk::prelude::*;
use gtk::{Label, Window, WindowType};
use gtk_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct TimerState {
    remaining_seconds: u64,
    expired: bool,
    locked: bool,
    grace_remaining_seconds: u64,
    #[serde(default)]
    stint_enabled: bool,
    #[serde(default)]
    stint_remaining_seconds: u64,
    #[serde(default)]
    on_break: bool,
    #[serde(default)]
    break_remaining_seconds: u64,
    #[serde(default)]
    start_remaining_seconds: u64,
    message: String,
}

struct Args {
    state_file: Option<PathBuf>,
    mode: String,
    duration: u64,
    position: String,
}

fn main() {
    let args = parse_args();

    if let Err(e) = gtk::init() {
        eprintln!("Failed to initialize GTK: {e}");
        std::process::exit(1);
    }

    let window = Window::new(WindowType::Toplevel);
    if let Some(screen) = gdk::Screen::default() {
        if let Some(visual) = screen.rgba_visual() {
            window.set_visual(Some(&visual));
        }
    }
    window.set_decorated(false);
    window.set_resizable(false);
    window.set_app_paintable(true);
    window.set_default_size(170, 42);
    window.init_layer_shell();
    window.set_namespace("limit-computer-time");
    window.set_layer(Layer::Overlay);
    window.set_exclusive_zone(-1);
    window.set_layer_shell_margin(Edge::Top, 10);
    window.set_layer_shell_margin(Edge::Right, 10);
    window.set_layer_shell_margin(Edge::Bottom, 10);
    window.set_layer_shell_margin(Edge::Left, 10);
    window.set_keyboard_mode(KeyboardMode::None);

    set_position(&window, &args.position);

    let label = Label::new(None);
    label.set_use_markup(true);
    label.set_justify(gtk::Justification::Center);
    label.set_xalign(0.5);
    label.set_yalign(0.5);
    label.set_size_request(170, 38);
    label.set_margin_top(8);
    label.set_margin_bottom(8);
    label.set_margin_start(10);
    label.set_margin_end(10);

    if let Some(state_file) = args.state_file {
        update_from_state_file(&label, &state_file);
        let state_label = label.clone();
        glib::timeout_add_local(Duration::from_secs(1), move || {
            update_from_state_file(&state_label, &state_file);
            ControlFlow::Continue
        });
    } else {
        run_standalone_timer(&label, args.mode, args.duration);
    }

    make_click_through(&window);

    window.add(&label);
    window.show_all();
    eprintln!("timer-overlay running at {}", args.position);

    window.connect_delete_event(|_, _: &gdk::Event| {
        eprintln!("Ignoring timer-overlay close request");
        Propagation::Stop
    });

    gtk::main();
}

/// Let every click and scroll fall through to whatever is under the overlay.
///
/// An empty input region does that on Wayland, but GDK sends it to the
/// compositor only when it changes, on the next commit of the current
/// `wl_surface`. gtk-layer-shell remaps the window (hide + show) whenever a
/// monitor is added or removed, and GDK destroys the `wl_surface` on hide and
/// creates a fresh one on show. The fresh surface starts with the default
/// input region, which takes all input, and GDK does not resend the empty one
/// because, from its point of view, nothing changed. So the region is set
/// again on every map. It is also set again whenever the size changes (the
/// countdown text changing width), so no resize path can leave a stale shape.
fn make_click_through(window: &Window) {
    fn apply(window: &Window) {
        window.input_shape_combine_region(Some(&gtk::cairo::Region::create()));
    }
    // Stored on the widget, so GTK also applies it on every (re)realize.
    apply(window);
    window.connect_map(apply);
    let last_size = std::cell::Cell::new((0, 0));
    window.connect_size_allocate(move |window, allocation| {
        let size = (allocation.width(), allocation.height());
        if last_size.replace(size) != size {
            apply(window);
        }
    });
}

fn set_position(window: &Window, position: &str) {
    match position {
        "top-right" => {
            window.set_anchor(Edge::Top, true);
            window.set_anchor(Edge::Right, true);
        }
        "top-left" => {
            window.set_anchor(Edge::Top, true);
            window.set_anchor(Edge::Left, true);
        }
        "bottom-right" => {
            window.set_anchor(Edge::Bottom, true);
            window.set_anchor(Edge::Right, true);
        }
        "bottom-left" => {
            window.set_anchor(Edge::Bottom, true);
            window.set_anchor(Edge::Left, true);
        }
        _ => {
            window.set_anchor(Edge::Top, true);
            window.set_anchor(Edge::Right, true);
        }
    }
}

fn update_from_state_file(label: &Label, path: &PathBuf) {
    if state_file_is_stale(path) {
        label.set_markup(&markup("#9ca3af", "LCT --:--:--", "daemon stopped"));
        return;
    }

    match fs::read_to_string(path)
        .ok()
        .and_then(|content| serde_json::from_str::<TimerState>(&content).ok())
    {
        Some(state) => label.set_markup(&markup_for_state(&state)),
        None => label.set_markup(&markup("#9ca3af", "LCT --:--:--", "waiting")),
    }
}

/// The daemon rewrites the state file every second; an old mtime means it is
/// not running and the countdown in the file is stale. A missing file falls
/// through to the "waiting" rendering instead.
fn state_file_is_stale(path: &PathBuf) -> bool {
    match fs::metadata(path).and_then(|meta| meta.modified()) {
        Ok(modified) => modified
            .elapsed()
            .map(|age| age.as_secs() > 10)
            .unwrap_or(false),
        Err(_) => false,
    }
}

fn markup_for_state(state: &TimerState) -> String {
    // Earliest-start gate takes highest priority.
    if state.start_remaining_seconds > 0 {
        if state.grace_remaining_seconds > 0 {
            return markup(
                "#ffd60a",
                &format!("Relock: {}", format_time(state.grace_remaining_seconds)),
                &state.message,
            );
        }
        return markup(
            "#ffd60a",
            &format!("Start: {}", format_time(state.start_remaining_seconds)),
            &state.message,
        );
    }

    if state.expired && state.grace_remaining_seconds > 0 {
        return markup(
            "#ff453a",
            &format!("Relock: {}", format_time(state.grace_remaining_seconds)),
            &state.message,
        );
    }

    if state.expired {
        return markup("#ff453a", "Time expired", &state.message);
    }

    if state.on_break {
        // If the user unlocked mid-break, show the relock countdown instead.
        if state.grace_remaining_seconds > 0 {
            return markup(
                "#0a84ff",
                &format!("Relock: {}", format_time(state.grace_remaining_seconds)),
                &state.message,
            );
        }
        return markup(
            "#0a84ff",
            &format!("Break: {}", format_time(state.break_remaining_seconds)),
            &state.message,
        );
    }

    let day_color = color_for_remaining(state.remaining_seconds);

    // With stint mode on, show two timers: daily time left and time until the
    // next forced break.
    if state.stint_enabled {
        let day_line = format!("Day: {}", format_time(state.remaining_seconds));
        let (break_line, break_color) = if state.locked {
            ("Break in: paused".to_string(), "#9ca3af")
        } else {
            (
                format!("Break in: {}", format_time(state.stint_remaining_seconds)),
                color_for_remaining(state.stint_remaining_seconds),
            )
        };
        return markup_two(day_color, &day_line, break_color, &break_line);
    }

    let status = if state.locked {
        "paused"
    } else {
        &state.message
    };
    markup(
        day_color,
        &format!("Time left: {}", format_time(state.remaining_seconds)),
        status,
    )
}

fn markup(color: &str, primary: &str, secondary: &str) -> String {
    format!(
        "<span font_desc=\"monospace 14\" weight=\"bold\" foreground=\"{color}\">{}</span>\n<span font_desc=\"monospace 9\" foreground=\"#cbd5e1\">{}</span>",
        escape(primary),
        escape(secondary)
    )
}

fn markup_two(
    primary_color: &str,
    primary: &str,
    secondary_color: &str,
    secondary: &str,
) -> String {
    format!(
        "<span font_desc=\"monospace 14\" weight=\"bold\" foreground=\"{primary_color}\">{}</span>\n<span font_desc=\"monospace 12\" weight=\"bold\" foreground=\"{secondary_color}\">{}</span>",
        escape(primary),
        escape(secondary)
    )
}

fn color_for_remaining(seconds: u64) -> &'static str {
    match seconds {
        0..=1799 => "#ff453a",
        1800..=3599 => "#ff9f0a",
        3600..=7199 => "#ffd60a",
        _ => "#30d158",
    }
}

fn run_standalone_timer(label: &Label, mode: String, duration: u64) {
    let is_countdown = mode == "countdown";
    let mut remaining = duration;
    set_standalone_markup(label, is_countdown, remaining);

    let label = label.clone();
    glib::timeout_add_local(Duration::from_secs(1), move || {
        if is_countdown {
            remaining = remaining.saturating_sub(1);
        } else {
            remaining += 1;
        }

        set_standalone_markup(&label, is_countdown, remaining);
        ControlFlow::Continue
    });
}

fn set_standalone_markup(label: &Label, is_countdown: bool, seconds: u64) {
    let prefix = if is_countdown { "Time left" } else { "Time" };
    label.set_markup(&markup(
        color_for_remaining(seconds),
        &format!("{prefix}: {}", format_time(seconds)),
        "standalone",
    ));
}

fn parse_args() -> Args {
    let mut state_file = None;
    let mut mode = String::from("countdown");
    let mut duration = 3600u64;
    let mut position = String::from("bottom-right");

    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--state-file" => {
                i += 1;
                if i < args.len() {
                    state_file = Some(PathBuf::from(&args[i]));
                }
            }
            "--mode" => {
                i += 1;
                if i < args.len() && matches!(args[i].as_str(), "countdown" | "elapsed") {
                    mode = args[i].clone();
                }
            }
            "--duration" => {
                i += 1;
                if i < args.len() {
                    duration = args[i].parse().unwrap_or(duration);
                }
            }
            "--position" => {
                i += 1;
                if i < args.len()
                    && matches!(
                        args[i].as_str(),
                        "top-right" | "top-left" | "bottom-right" | "bottom-left"
                    )
                {
                    position = args[i].clone();
                }
            }
            _ => {}
        }
        i += 1;
    }

    Args {
        state_file,
        mode,
        duration,
        position,
    }
}

fn format_time(total_seconds: u64) -> String {
    let h = total_seconds / 3600;
    let m = (total_seconds % 3600) / 60;
    let s = total_seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_time_as_hh_mm_ss() {
        assert_eq!(format_time(0), "00:00:00");
        assert_eq!(format_time(3_661), "01:01:01");
        assert_eq!(format_time(86_400), "24:00:00");
    }

    #[test]
    fn escapes_markup_sensitive_characters() {
        assert_eq!(escape("a<&>b"), "a&lt;&amp;&gt;b");
    }
}
