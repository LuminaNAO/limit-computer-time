//! The overlay must never take pointer input: every click and scroll on its
//! area has to reach the window underneath, in every position, after the
//! countdown text changes width, and after the overlay's surface is re-created.
//!
//! This runs the real `timer-overlay` binary in a private headless sway
//! (wlr-layer-shell + wlr-virtual-pointer), with a click-logging GTK window
//! underneath it, and drives a virtual pointer over the overlay. Nothing
//! touches the desktop of the user running the test.
//!
//! Needs `sway` and `swaymsg` on PATH (and `grim` for the check that the
//! overlay is still drawn on top), so it is ignored by default:
//!
//! ```text
//! cargo test -p timer-overlay --test click_through -- --ignored --test-threads=1
//! ```
//!
//! It fails on 69bacbd (the empty input region is lost when gtk-layer-shell
//! re-creates the surface after a monitor change) and passes with the fix.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const SCREEN: (i32, i32) = (1280, 720);
/// Layer-shell margin the overlay sets on every edge.
const MARGIN: i32 = 10;
const PROBE_ENV: &str = "LCT_CLICK_PROBE";

/// The click-logging client: a plain GTK window that sway tiles over the whole
/// output, printing every button press and scroll it receives. Run as a child
/// process of the main test (see `Probe::start`), never on its own.
#[test]
#[ignore]
fn click_probe() {
    use gtk::prelude::*;
    if std::env::var_os(PROBE_ENV).is_none() {
        return;
    }
    gtk::init().expect("GTK init");
    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("lct-click-probe");
    window.add_events(gtk::gdk::EventMask::BUTTON_PRESS_MASK | gtk::gdk::EventMask::SCROLL_MASK);
    window.connect_button_press_event(|_, event| {
        if event.event_type() == gtk::gdk::EventType::ButtonPress {
            let (x, y) = event.position();
            println!("PROBE PRESS {} {}", x.round() as i32, y.round() as i32);
        }
        glib::Propagation::Stop
    });
    window.connect_scroll_event(|_, event| {
        let (x, y) = event.position();
        println!("PROBE SCROLL {} {}", x.round() as i32, y.round() as i32);
        glib::Propagation::Stop
    });
    window.connect_map(|_| println!("PROBE READY"));
    window.show_all();
    gtk::main();
}

#[test]
#[ignore]
fn overlay_is_click_through_everywhere() {
    if which("sway").is_none() || which("swaymsg").is_none() {
        panic!("sway and swaymsg are needed for this test");
    }
    let sway = Sway::start();
    let probe = Probe::start(&sway);
    let mut pointer = VirtualPointer::connect(&sway);

    for position in ["bottom-right", "bottom-left", "top-right", "top-left"] {
        check_position(&sway, &probe, &mut pointer, position);
    }
}

fn check_position(sway: &Sway, probe: &Probe, pointer: &mut VirtualPointer, position: &str) {
    let state = sway.dir.join(format!("state-{position}.json"));
    write_state(&state, "short");
    let overlay = Overlay::start(sway, &state, position);

    let start = overlay.rect(position, 0);
    let configured = overlay.configure_count();
    expect_visible(sway, start, &format!("{position}: at start"));
    expect_click_through(
        probe,
        pointer,
        start.center(),
        &format!("{position}: at start"),
    );

    // A longer status line makes the label, and so the surface, wider.
    write_state(
        &state,
        "a much longer status line that makes the overlay a lot wider than before",
    );
    let wide = overlay.rect(position, configured);
    assert!(
        wide.w > start.w + 40,
        "{position}: the overlay did not get wider ({start:?} -> {wide:?})"
    );
    let new_area = if position.ends_with("right") {
        (wide.x + (start.x - wide.x) / 2, wide.center().1)
    } else {
        (start.x + start.w + (wide.w - start.w) / 2, wide.center().1)
    };
    expect_click_through(
        probe,
        pointer,
        wide.center(),
        &format!("{position}: after the text got wider"),
    );
    expect_click_through(
        probe,
        pointer,
        new_area,
        &format!("{position}: on the newly covered area"),
    );
    expect_scroll_through(
        probe,
        pointer,
        wide.center(),
        &format!("{position}: scroll after widening"),
    );

    // Adding and removing a monitor makes gtk-layer-shell hide and show the
    // window, which gives it a brand new wl_surface.
    let remaps_before = overlay.configure_count();
    sway.msg(&["create_output"]);
    thread::sleep(Duration::from_millis(500));
    let extra = sway
        .outputs()
        .into_iter()
        .find(|name| name != "HEADLESS-1")
        .expect("second output");
    sway.msg(&["output", &extra, "unplug"]);
    let remapped = overlay.rect(position, remaps_before);
    expect_visible(sway, remapped, &format!("{position}: after re-creation"));
    expect_click_through(
        probe,
        pointer,
        remapped.center(),
        &format!("{position}: after the surface was re-created"),
    );
    expect_scroll_through(
        probe,
        pointer,
        remapped.center(),
        &format!("{position}: scroll after re-creation"),
    );

    // And a width change on the new surface. (A GTK window grows with its
    // content but does not shrink back, so this makes it wider again.)
    let configured = overlay.configure_count();
    write_state(
        &state,
        "an even longer status line, so that the re-created overlay has to grow once more",
    );
    let wider = overlay.rect(position, configured);
    assert!(
        wider.w > remapped.w,
        "{position}: the re-created overlay did not get wider"
    );
    expect_click_through(
        probe,
        pointer,
        wider.center(),
        &format!("{position}: resize after re-creation"),
    );
}

/// The overlay is still drawn above the window beneath: its countdown is
/// yellow for 4000 s left (`#ffd60a`), and the probe window has no yellow.
fn expect_visible(sway: &Sway, rect: Rect, what: &str) {
    if which("grim").is_none() {
        eprintln!("grim not found; skipping the visibility check ({what})");
        return;
    }
    let out = isolated(Command::new("grim"), &sway.dir, &sway.runtime)
        .env("WAYLAND_DISPLAY", &sway.display)
        .args(["-t", "ppm", "-g"])
        .arg(format!("{},{} {}x{}", rect.x, rect.y, rect.w, rect.h))
        .arg("-")
        .output()
        .expect("grim");
    assert!(out.status.success(), "grim failed");
    // Binary PPM: "P6\n<w> <h>\n255\n" then RGB bytes.
    let data = out.stdout;
    let mut newlines = 0;
    let start = data
        .iter()
        .position(|b| {
            newlines += (*b == b'\n') as u32;
            newlines == 3
        })
        .expect("PPM header")
        + 1;
    let (pixels, _) = data[start..].as_chunks::<3>();
    let yellow = pixels
        .iter()
        .filter(|[r, g, b]| *r > 200 && *g > 170 && *b < 90)
        .count();
    assert!(
        yellow > 20,
        "{what}: the overlay text is not visible on top ({yellow} yellow pixels)"
    );
    eprintln!("{what}: overlay visible ({yellow} yellow pixels)");
}

fn expect_click_through(probe: &Probe, pointer: &mut VirtualPointer, at: (i32, i32), what: &str) {
    let seen = probe.count();
    pointer.move_to(at);
    pointer.click();
    assert!(
        probe.wait_for("PRESS", at, seen),
        "{what}: a click at {at:?} on the overlay did not reach the window beneath it"
    );
}

fn expect_scroll_through(probe: &Probe, pointer: &mut VirtualPointer, at: (i32, i32), what: &str) {
    let seen = probe.count();
    pointer.move_to(at);
    pointer.scroll();
    assert!(
        probe.wait_for("SCROLL", at, seen),
        "{what}: a scroll at {at:?} on the overlay did not reach the window beneath it"
    );
}

fn write_state(path: &Path, message: &str) {
    let json = format!(
        r#"{{"date":"2026-12-04","remaining_seconds":4000,"expired":false,"locked":false,"grace_remaining_seconds":0,"message":"{message}"}}"#
    );
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, json).unwrap();
    fs::rename(tmp, path).unwrap();
}

fn which(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
}

/// Kill and reap on drop, so a failed assertion leaves nothing running.
struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Lines a child writes, collected by a reader thread.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<String>>>);

impl Lines {
    fn follow(&self, stream: impl Read + Send + 'static) {
        let lines = self.0.clone();
        thread::spawn(move || {
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                lines.lock().unwrap().push(line);
            }
        });
    }

    fn snapshot(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn wait_until<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

struct Sway {
    dir: PathBuf,
    runtime: PathBuf,
    socket: PathBuf,
    display: String,
    _proc: Proc,
}

impl Sway {
    fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("lct-click-through-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let runtime = dir.join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o700)).unwrap();
        let config = dir.join("sway.conf");
        fs::write(
            &config,
            format!(
                "output HEADLESS-1 resolution {}x{} position 0 0\n\
                 default_border none\nfocus_follows_mouse no\n",
                SCREEN.0, SCREEN.1
            ),
        )
        .unwrap();

        let log = fs::File::create(dir.join("sway.log")).unwrap();
        let child = isolated(Command::new("sway"), &dir, &runtime)
            .arg("-c")
            .arg(&config)
            .env("WLR_BACKENDS", "headless")
            .env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDERER", "pixman")
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .expect("start sway");
        let proc = Proc(child);

        let (socket, display) = wait_until(Duration::from_secs(10), || {
            let entries: Vec<String> = fs::read_dir(&runtime)
                .ok()?
                .filter_map(|e| e.ok()?.file_name().into_string().ok())
                .collect();
            let socket = entries.iter().find(|n| n.starts_with("sway-ipc."))?;
            let display = entries
                .iter()
                .find(|n| n.starts_with("wayland-") && !n.ends_with(".lock"))?;
            Some((runtime.join(socket), display.clone()))
        })
        .expect("sway did not start; see sway.log in the temp dir");

        Self {
            dir,
            runtime,
            socket,
            display,
            _proc: proc,
        }
    }

    fn client(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = isolated(Command::new(program), &self.dir, &self.runtime);
        command
            .env("WAYLAND_DISPLAY", &self.display)
            .env("GDK_BACKEND", "wayland");
        command
    }

    fn msg(&self, args: &[&str]) -> String {
        let out = isolated(Command::new("swaymsg"), &self.dir, &self.runtime)
            .arg("-s")
            .arg(&self.socket)
            .args(args)
            .output()
            .expect("swaymsg");
        assert!(out.status.success(), "swaymsg {args:?} failed");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn outputs(&self) -> Vec<String> {
        self.msg(&["-t", "get_outputs", "-r"])
            .split("\"name\": \"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next().map(str::to_string))
            .collect()
    }
}

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A command that cannot reach the user's own session: private HOME and
/// runtime dir, no session bus, no X or Wayland display of the caller.
fn isolated(mut command: Command, home: &Path, runtime: &Path) -> Command {
    command
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("XDG_RUNTIME_DIR", runtime)
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("DBUS_SESSION_BUS_ADDRESS", "disabled:")
        .env("NO_AT_BRIDGE", "1")
        .env("GTK_A11Y", "none")
        .stdin(Stdio::null());
    command
}

struct Probe {
    lines: Lines,
    _proc: Proc,
}

impl Probe {
    fn start(sway: &Sway) -> Self {
        let mut child = sway
            .client(std::env::current_exe().unwrap())
            .args([
                "click_probe",
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(PROBE_ENV, "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the click probe");
        let lines = Lines::default();
        lines.follow(child.stdout.take().unwrap());
        let probe = Self {
            lines,
            _proc: Proc(child),
        };
        wait_until(Duration::from_secs(10), || {
            probe
                .lines
                .snapshot()
                .iter()
                // libtest prints "test click_probe ... " without a newline first.
                .any(|l| l.ends_with("PROBE READY"))
                .then_some(())
        })
        .expect("the click probe window did not appear");
        // Let sway finish laying it out.
        thread::sleep(Duration::from_millis(500));
        probe
    }

    fn events(&self) -> Vec<String> {
        self.lines
            .snapshot()
            .into_iter()
            .filter_map(|l| l.find("PROBE ").map(|i| l[i..].to_string()))
            .filter(|l| l.starts_with("PROBE PRESS") || l.starts_with("PROBE SCROLL"))
            .collect()
    }

    fn count(&self) -> usize {
        self.events().len()
    }

    /// True when a `kind` event at `at` (within a pixel) arrives after the
    /// first `seen` events.
    fn wait_for(&self, kind: &str, at: (i32, i32), seen: usize) -> bool {
        wait_until(Duration::from_secs(3), || {
            self.events()[seen..]
                .iter()
                .any(|line| {
                    let parts: Vec<&str> = line.split_whitespace().collect();
                    let x: i32 = parts[2].parse().unwrap_or(i32::MIN);
                    let y: i32 = parts[3].parse().unwrap_or(i32::MIN);
                    parts[1] == kind && (x - at.0).abs() <= 1 && (y - at.1).abs() <= 1
                })
                .then_some(())
        })
        .is_some()
    }
}

#[derive(Debug, Clone, Copy)]
struct Rect {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Rect {
    fn center(&self) -> (i32, i32) {
        (self.x + self.w / 2, self.y + self.h / 2)
    }
}

struct Overlay {
    debug: Lines,
    _proc: Proc,
}

impl Overlay {
    fn start(sway: &Sway, state: &Path, position: &str) -> Self {
        let mut child = sway
            .client(env!("CARGO_BIN_EXE_timer-overlay"))
            .arg("--state-file")
            .arg(state)
            .args(["--position", position])
            // The protocol log tells us the size the compositor gave the
            // layer surface, so the test clicks where the overlay really is.
            .env("WAYLAND_DEBUG", "1")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start timer-overlay");
        let debug = Lines::default();
        debug.follow(child.stderr.take().unwrap());
        Self {
            debug,
            _proc: Proc(child),
        }
    }

    /// Sizes from every `zwlr_layer_surface_v1.configure` event so far.
    fn configures(&self) -> Vec<(i32, i32)> {
        self.debug
            .snapshot()
            .iter()
            .filter(|l| {
                l.contains("zwlr_layer_surface_v1")
                    && l.contains(".configure(")
                    && !l.contains("->")
            })
            .filter_map(|l| {
                let args = l.split(".configure(").nth(1)?.trim_end_matches(')');
                let nums: Vec<i32> = args
                    .split(',')
                    .filter_map(|a| a.trim().parse().ok())
                    .collect();
                (nums.len() == 3).then(|| (nums[1], nums[2]))
            })
            .collect()
    }

    fn configure_count(&self) -> usize {
        self.configures().len()
    }

    /// Screen rectangle of the overlay once more than `after` configures have
    /// arrived and no new one has come for a moment, from the latest one.
    fn rect(&self, position: &str, after: usize) -> Rect {
        wait_until(Duration::from_secs(5), || {
            (self.configure_count() > after).then_some(())
        })
        .unwrap_or_else(|| panic!("{position}: no layer surface configure after #{after}"));
        let mut count = self.configure_count();
        loop {
            thread::sleep(Duration::from_millis(400));
            let now = self.configure_count();
            if now == count {
                break;
            }
            count = now;
        }
        let (w, h) = *self.configures().last().unwrap();
        let x = if position.ends_with("right") {
            SCREEN.0 - MARGIN - w
        } else {
            MARGIN
        };
        let y = if position.starts_with("bottom") {
            SCREEN.1 - MARGIN - h
        } else {
            MARGIN
        };
        Rect { x, y, w, h }
    }
}

/// Minimal zwlr_virtual_pointer_v1 client written straight on the Wayland
/// wire, so the test needs no extra tools or crates.
struct VirtualPointer {
    stream: UnixStream,
    time: u32,
}

const WL_DISPLAY: u32 = 1;
const REGISTRY: u32 = 2;
const SYNC_CALLBACK: u32 = 3;
const MANAGER: u32 = 4;
const POINTER: u32 = 5;

impl VirtualPointer {
    fn connect(sway: &Sway) -> Self {
        let mut stream =
            UnixStream::connect(sway.runtime.join(&sway.display)).expect("connect to sway");
        stream
            .write_all(
                &[
                    request(WL_DISPLAY, 1, &[REGISTRY]),
                    request(WL_DISPLAY, 0, &[SYNC_CALLBACK]),
                ]
                .concat(),
            )
            .unwrap();

        let mut manager_name = None;
        let mut buf = Vec::new();
        'read: loop {
            let mut chunk = [0u8; 4096];
            let n = stream.read(&mut chunk).expect("read registry");
            assert!(n > 0, "sway closed the connection");
            buf.extend_from_slice(&chunk[..n]);
            while buf.len() >= 8 {
                let object = u32::from_le_bytes(buf[0..4].try_into().unwrap());
                let header = u32::from_le_bytes(buf[4..8].try_into().unwrap());
                let size = (header >> 16) as usize;
                if buf.len() < size {
                    break;
                }
                let body: Vec<u8> = buf[8..size].to_vec();
                buf.drain(..size);
                if object == REGISTRY && header & 0xffff == 0 {
                    let name = u32::from_le_bytes(body[0..4].try_into().unwrap());
                    let len = u32::from_le_bytes(body[4..8].try_into().unwrap()) as usize;
                    if &body[8..8 + len - 1] == b"zwlr_virtual_pointer_manager_v1" {
                        manager_name = Some(name);
                    }
                }
                if object == SYNC_CALLBACK {
                    break 'read;
                }
            }
        }
        let name = manager_name.expect("sway offers no zwlr_virtual_pointer_manager_v1");

        let mut bind = name.to_le_bytes().to_vec();
        bind.extend(wire_string("zwlr_virtual_pointer_manager_v1"));
        bind.extend(1u32.to_le_bytes());
        bind.extend(MANAGER.to_le_bytes());
        stream.write_all(&raw_request(REGISTRY, 0, &bind)).unwrap();
        // create_virtual_pointer(seat: null, id)
        stream
            .write_all(&request(MANAGER, 0, &[0, POINTER]))
            .unwrap();
        let mut pointer = Self { stream, time: 0 };
        // The new device needs a moment before sway routes its events.
        thread::sleep(Duration::from_millis(300));
        pointer.move_to((1, 1));
        pointer
    }

    fn tick(&mut self) -> u32 {
        self.time += 20;
        self.time
    }

    fn send(&mut self, bytes: &[u8]) {
        let frame = request(POINTER, 4, &[]);
        self.stream.write_all(&[bytes, &frame].concat()).unwrap();
        thread::sleep(Duration::from_millis(80));
    }

    fn move_to(&mut self, (x, y): (i32, i32)) {
        let t = self.tick();
        self.send(&request(
            POINTER,
            1,
            &[t, x as u32, y as u32, SCREEN.0 as u32, SCREEN.1 as u32],
        ));
    }

    fn click(&mut self) {
        const BTN_LEFT: u32 = 0x110;
        let t = self.tick();
        self.send(&request(POINTER, 2, &[t, BTN_LEFT, 1]));
        let t = self.tick();
        self.send(&request(POINTER, 2, &[t, BTN_LEFT, 0]));
    }

    fn scroll(&mut self) {
        let t = self.tick();
        // axis_source(wheel), then axis(vertical, 10.0 in wl_fixed)
        let source = request(POINTER, 5, &[0]);
        let axis = request(POINTER, 3, &[t, 0, 10 * 256]);
        self.send(&[source, axis].concat());
    }
}

fn request(object: u32, opcode: u32, args: &[u32]) -> Vec<u8> {
    let body: Vec<u8> = args.iter().flat_map(|a| a.to_le_bytes()).collect();
    raw_request(object, opcode, &body)
}

fn raw_request(object: u32, opcode: u32, body: &[u8]) -> Vec<u8> {
    let size = (8 + body.len()) as u32;
    let mut out = object.to_le_bytes().to_vec();
    out.extend(((size << 16) | opcode).to_le_bytes());
    out.extend_from_slice(body);
    out
}

fn wire_string(s: &str) -> Vec<u8> {
    let mut bytes = s.as_bytes().to_vec();
    bytes.push(0);
    let len = bytes.len() as u32;
    while !bytes.len().is_multiple_of(4) {
        bytes.push(0);
    }
    [len.to_le_bytes().to_vec(), bytes].concat()
}
