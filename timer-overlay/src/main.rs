use std::process::Command;

use std::time::Duration;

use glib::{ControlFlow, Propagation};
use gtk::gdk;
use gtk::prelude::*;
use gtk::{Label, Window, WindowType};
use gtk_layer_shell::{Edge, Layer, LayerShell};

fn main() {
    // Parse CLI arguments
    let args: Vec<String> = std::env::args().collect();
    let (mode, duration, position) = parse_args(&args);

    // Initialize GTK
    if let Err(e) = gtk::init() {
        eprintln!("Failed to initialize GTK: {}", e);
        std::process::exit(1);
    }

    // Create window
    let window = Window::new(WindowType::Toplevel);
    window.set_decorated(false);
    window.set_resizable(false);
    window.set_app_paintable(true);

    // Initialize as a layer-shell surface
    window.init_layer_shell();
    window.set_layer(Layer::Overlay);
    window.set_exclusive_zone(-1);
    // Disable keyboard focus (deprecated in 0.6, but still safe)
    #[allow(deprecated)]
    window.set_keyboard_interactivity(false);

    // Set anchors based on position
    match position.as_str() {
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
            // Default to top-right
            window.set_anchor(Edge::Top, true);
            window.set_anchor(Edge::Right, true);
        }
    }

    // Create timer label
    let label = Label::new(None);
    label.set_use_markup(true);

    // Initial display
    if mode == "countdown" {
        label.set_markup(&format!(
            "<span foreground=\"#00ffcc\" font_family=\"monospace\" font_size=\"14\">Time left: {}</span>",
            format_time(duration)
        ));
    } else {
        label.set_markup(&format!(
            "<span foreground=\"#00ffcc\" font_family=\"monospace\" font_size=\"14\">Time: 00:00:00</span>"
        ));
    }

    window.add(&label);
    window.show_all();

    // Timer logic using glib timeout
    let is_countdown = mode == "countdown";
    let mut remaining = duration;

    glib::timeout_add_local(Duration::from_secs(1), move || {
        if is_countdown {
            if remaining > 0 {
                remaining -= 1;
            } else {
                // Time expired — lock the screen
                if let Err(e) = lock_screen() {
                    eprintln!("Failed to lock screen: {}", e);
                }
                // Keep running but show zero
            }
            label.set_markup(&format!(
                "<span foreground=\"#00ffcc\" font_family=\"monospace\" font_size=\"14\">Time left: {}</span>",
                format_time(remaining)
            ));
        } else {
            // Elapsed mode
            remaining += 1;
            label.set_markup(&format!(
                "<span foreground=\"#00ffcc\" font_family=\"monospace\" font_size=\"14\">Time: {}</span>",
                format_time(remaining)
            ));
        }

        ControlFlow::Continue
    });

    // Handle window close
    window.connect_delete_event(|_, _: &gdk::Event| {
        gtk::main_quit();
        Propagation::Proceed
    });

    gtk::main();
}

/// Parse command-line arguments.
/// Returns: (mode, duration_seconds, position)
fn parse_args(args: &[String]) -> (String, u64, String) {
    let mut mode = String::from("countdown");
    let mut duration = 3600u64;
    let mut position = String::from("top-right");

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" => {
                i += 1;
                if i < args.len() {
                    let val = args[i].as_str();
                    if val == "countdown" || val == "elapsed" {
                        mode = val.to_string();
                    } else {
                        eprintln!("Unknown mode '{}'. Using 'countdown'.", val);
                    }
                }
            }
            "--duration" => {
                i += 1;
                if i < args.len() {
                    if let Ok(v) = args[i].parse::<u64>() {
                        duration = v;
                    } else {
                        eprintln!(
                            "Invalid duration '{}'. Using default 3600.",
                            args[i]
                        );
                    }
                }
            }
            "--position" => {
                i += 1;
                if i < args.len() {
                    let val = args[i].as_str();
                    match val {
                        "top-right" | "top-left" | "bottom-right" | "bottom-left" => {
                            position = val.to_string();
                        }
                        _ => {
                            eprintln!(
                                "Unknown position '{}'. Using 'top-right'.",
                                val
                            );
                        }
                    }
                }
            }
            _ => {
                // Ignore unknown arguments
            }
        }
        i += 1;
    }

    (mode, duration, position)
}

/// Format seconds into HH:MM:SS.
fn format_time(total_seconds: u64) -> String {
    let h = total_seconds / 3600;
    let m = (total_seconds % 3600) / 60;
    let s = total_seconds % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

/// Lock the screen via qdbus6 (KDE Plasma).
fn lock_screen() -> Result<(), String> {
    let output = Command::new("qdbus6")
        .args(&[
            "org.freedesktop.ScreenSaver",
            "/ScreenSaver",
            "org.freedesktop.ScreenSaver.Lock",
        ])
        .output()
        .map_err(|e| format!("qdbus6 error: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("Lock failed: {}", stderr.trim()));
    }

    Ok(())
}
