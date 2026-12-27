//! The layer surface against a compositor that lives in the test.

mod compositor;

use super::adapter::{use_session, LayerShellWindow};
use super::logic::{Axis, Scale};
use super::wayland::{Event, Session};
use super::{for_marquee, has_failed, is_layered, on_touch, place, LauncherPlatform};
use crate::monitor::MonInfo;
use compositor::{Compositor, OutputSpec, Transform};
use slint::platform::{EventLoopProxy, Platform, WindowAdapter};
use slint::winit_030::winit::event::TouchPhase;
use slint::{ComponentHandle, PlatformError};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use wayland_client::Connection;

const MAIN: OutputSpec = ("DP-1", (0, 0), (2560, 1440), 1, Transform::Normal);
const SECOND: OutputSpec = ("HDMI-A-1", (2560, 0), (1920, 1080), 1, Transform::Normal);

/// None where there is no libwayland-client to load, as on a bare CI machine.
fn connect(outputs: &[OutputSpec], layers: bool) -> Option<(Compositor, Result<Session, String>)> {
    let (compositor, socket) = Compositor::start(outputs, layers);
    match Connection::from_socket(socket) {
        Ok(conn) => Some((compositor, Session::new(conn))),
        Err(e) => {
            eprintln!("skipped: {e}");
            None
        }
    }
}

fn monitor(spec: OutputSpec) -> MonInfo {
    let (name, (left, top), (width, height), ..) = spec;
    MonInfo {
        name: name.into(),
        left,
        top,
        width,
        height,
        primary: left == 0,
        hmonitor: 1,
    }
}

fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(20), "no {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Everything up to and including the first event `last` accepts.
fn events_until(session: &Session, last: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut all = Vec::new();
    wait_for("such event", || {
        all.extend(session.poll().unwrap().into_iter().map(|(_, e)| e));
        all.iter().any(&last)
    });
    all
}

#[test]
fn without_layer_shell_there_is_a_reason_to_fall_back() {
    if let Some((_compositor, session)) = connect(&[MAIN, SECOND], false) {
        let why = session.err().expect("no layer shell to use");
        assert!(why.contains("zwlr_layer_shell_v1"), "{why}");
    }
}

#[test]
fn the_surface_covers_its_monitor_and_refuses_the_keyboard() {
    let Some((compositor, session)) = connect(&[MAIN, SECOND], true) else {
        return;
    };
    let session = session.unwrap();
    let output = session.find_output(&monitor(SECOND)).unwrap();
    let surface = session.open(output).unwrap();
    compositor.run(|s, _| {
        use wayland_protocols_wlr::layer_shell::v1::server::{
            zwlr_layer_shell_v1::Layer, zwlr_layer_surface_v1::KeyboardInteractivity,
        };
        let role = s.role.as_ref().unwrap();
        assert_eq!(role.output, "HDMI-A-1");
        assert_eq!(role.keyboard, Some(KeyboardInteractivity::None));
        assert_eq!(role.layer_kind, Layer::Top);
        assert_eq!((role.anchor, role.zone), (0b1111, -1));
        // Committed without a buffer, to be told the size.
        assert_eq!((s.commits, s.frames), (1, 0));
        assert!(!s.keyboard_asked_for);
    });

    assert_eq!(session.scale(output), Scale::Whole(1));
    let serial = compositor.run(|s, _| {
        s.preferred_scale(150);
        s.configure(1536, 864)
    });
    let events = events_until(&session, |e| matches!(e, Event::Configure { .. }));
    let size = (1536, 864);
    assert!(events.contains(&Event::Rescaled));
    assert!(events.contains(&Event::Configure { serial, size }));
    assert_eq!(session.scale(output), Scale::Fractional(150));
    surface.ack(serial);
    surface.set_size(size, session.scale(output));
    session.flush();
    compositor.run(move |s, _| {
        assert_eq!(s.role.as_ref().unwrap().acked, Some(serial));
        assert_eq!((s.buffer_scale, s.destination), (1, Some((1536, 864))));
    });

    // The scale of the monitor it is on matters, the main one's doesn't.
    let rescaled = |name: &'static str| {
        compositor.run(move |s, _| {
            s.rescale(name, 2);
            s.touch_down(0, 1.0, 1.0);
            s.touch_up(0);
        });
        let up = |e: &Event| {
            matches!(
                e,
                Event::Touch {
                    phase: TouchPhase::Ended,
                    ..
                }
            )
        };
        events_until(&session, up).contains(&Event::Rescaled)
    };
    assert!(!rescaled("DP-1"));
    assert!(rescaled("HDMI-A-1"));
    session.close(surface);
    compositor.run(|s, _| assert!(s.role.is_none()));
}

#[test]
fn a_turned_monitor_is_as_large_as_it_looks() {
    // A tall monitor and one that isn't, out of the same panel.
    const TALL: OutputSpec = ("DP-2", (0, 0), (1920, 1080), 1, Transform::_90);
    const FLIPPED: OutputSpec = ("DP-3", (0, 0), (1280, 720), 1, Transform::Flipped270);
    const UPSIDE_DOWN: OutputSpec = ("DP-4", (0, 0), (1920, 1080), 1, Transform::_180);
    let outputs = [UPSIDE_DOWN, TALL, FLIPPED];
    let Some((_compositor, session)) = connect(&outputs, true) else {
        return;
    };
    let session = session.unwrap();
    let find = |name: &str, width, height| {
        session.find_output(&MonInfo {
            name: name.into(),
            width,
            height,
            ..monitor(TALL)
        })
    };
    let [upside_down, tall, flipped] =
        ["DP-4", "DP-2", "DP-3"].map(|name| find(name, 1, 1).expect(name));
    assert_eq!(session.output_size(upside_down), (1920, 1080));
    assert_eq!(session.output_size(tall), (1080, 1920));
    assert_eq!(session.output_size(flipped), (720, 1280));
    // By size, for a tool that calls them something else.
    assert_eq!(find("Panel", 1080, 1920), Some(tall));
    assert_eq!(find("Panel", 720, 1280), Some(flipped));
    // As hyprctl has it.
    assert_eq!(find("Panel", 1280, 720), Some(flipped));
}

#[test]
fn input_arrives_with_its_position_and_stays_with_its_surface() {
    let Some((compositor, session)) = connect(&[MAIN, SECOND], true) else {
        return;
    };
    let session = session.unwrap();
    let output = session.find_output(&monitor(SECOND)).unwrap();
    let surface = session.open(output).unwrap();
    let touch = |id, phase, at| Event::Touch { id, phase, at };

    compositor.run(|s, _| {
        s.touch_down(0, 10.0, 20.0);
        s.touch_down(1, 30.0, 40.0);
        s.touch_motion(1, 35.5, 45.0);
        s.touch_up(1);
        s.touch_motion(7, 1.0, 1.0);
        s.touch_cancel();
        s.pointer_enter(5.0, 6.0);
        s.pointer_click(0x110);
        s.pointer_wheel(15.0, 120);
        s.pointer_leave();
    });
    let at = (5.0, 6.0);
    let button = |pressed| Event::PointerButton {
        code: 0x110,
        pressed,
        at,
    };
    assert_eq!(
        events_until(&session, |e| *e == Event::PointerLeft),
        [
            touch(0, TouchPhase::Started, (10.0, 20.0)),
            touch(1, TouchPhase::Started, (30.0, 40.0)),
            touch(1, TouchPhase::Moved, (35.5, 45.0)),
            // A lifted finger is where it was last; an unknown one is nowhere.
            touch(1, TouchPhase::Ended, (35.5, 45.0)),
            touch(0, TouchPhase::Cancelled, (0.0, 0.0)),
            Event::PointerMoved(at),
            button(true),
            button(false),
            Event::PointerAxis {
                axis: Axis {
                    pixels: (0.0, 15.0),
                    steps: (0, 120)
                },
                at
            },
            Event::PointerLeft,
        ]
    );

    // Down on the first surface, up after it was replaced.
    compositor.run(|s, _| s.touch_down(3, 1.0, 1.0));
    let down = |e: &Event| matches!(e, Event::Touch { id: 3, .. });
    events_until(&session, down);
    session.close(surface);
    let main = session.find_output(&monitor(MAIN)).unwrap();
    let _surface = session.open(main).unwrap();
    compositor.run(|s, _| {
        assert_eq!(s.role.as_ref().unwrap().output, "DP-1");
        s.touch_up(3);
        s.touch_down(4, 2.0, 2.0);
    });
    let events = events_until(&session, |e| matches!(e, Event::Touch { id: 4, .. }));
    assert!(!events.iter().any(down), "a finger of the old surface");
}

#[test]
fn outputs_come_and_go() {
    let Some((compositor, session)) = connect(&[MAIN], true) else {
        return;
    };
    let session = session.unwrap();
    assert_eq!(session.find_output(&monitor(SECOND)), None);
    let poll = |ready: &dyn Fn() -> bool| {
        wait_for("change of outputs", || {
            session.poll().unwrap();
            ready()
        });
    };

    compositor.run(|s, handle| s.plug(handle, SECOND));
    // Its name comes after the output itself.
    poll(&|| session.find_output(&monitor(SECOND)).is_some());
    let first = session.find_output(&monitor(SECOND)).unwrap();
    assert_eq!(session.output_size(first), (1920, 1080));
    let surface = session.open(first).unwrap();

    compositor.run(|s, handle| {
        s.close();
        s.unplug(handle, "HDMI-A-1");
    });
    poll(&|| !session.has_output(first));
    assert_eq!(session.find_output(&monitor(SECOND)), None);
    assert!(session.open(first).is_none());
    session.close(surface);

    compositor.run(|s, handle| s.plug(handle, SECOND));
    poll(&|| session.find_output(&monitor(SECOND)).is_some());
    assert_ne!(session.find_output(&monitor(SECOND)), Some(first));
}

#[test]
fn a_lost_connection_is_an_error_not_a_hang() {
    let Some((compositor, session)) = connect(&[MAIN], true) else {
        return;
    };
    let session = session.unwrap();
    assert!(session.poll().unwrap().is_empty());
    drop(compositor);
    wait_for("error", || session.poll().is_err());
}

#[test]
fn the_watcher_calls_once_until_its_call_is_handled() {
    let Some((compositor, session)) = connect(&[MAIN], true) else {
        return;
    };
    let session = session.unwrap();
    let (tx, calls) = mpsc::channel();
    session.watch(move || tx.send(()).is_ok()).unwrap();
    let soon = Duration::from_secs(20);
    let quiet = Duration::from_millis(50);
    assert!(calls.recv_timeout(quiet).is_err(), "nothing to read yet");

    let output = session.find_output(&monitor(MAIN)).unwrap();
    let _surface = session.open(output).unwrap();
    compositor.run(|s, _| s.configure(10, 10));
    calls.recv_timeout(soon).unwrap();
    // The socket is still readable. That must not turn into a busy loop.
    assert!(calls.recv_timeout(quiet).is_err());
    let events = events_until(&session, |e| matches!(e, Event::Configure { .. }));
    assert!(!events.is_empty());
    session.handled();
    assert!(calls.recv_timeout(quiet).is_err());

    compositor.run(|s, _| s.configure(20, 20));
    calls.recv_timeout(soon).unwrap();
    session.handled();
    drop(session);
    // The thread ends and lets go of its end of the channel.
    wait_for("end of the watcher", || {
        calls.try_recv() == Err(mpsc::TryRecvError::Disconnected)
    });
}

/// Counts the windows it is asked for, which Slint's test backend makes.
struct Fallback {
    windows: Rc<Cell<u32>>,
}

impl Platform for Fallback {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.windows.set(self.windows.get() + 1);
        Err(PlatformError::Other("fallback".into()))
    }
}

#[test]
fn only_the_marquee_is_offered_a_layer_and_everything_else_is_passed_on() {
    let windows = Rc::new(Cell::new(0));
    let platform = LauncherPlatform {
        inner: Fallback {
            windows: windows.clone(),
        },
    };
    // The launcher's own window: the layer isn't even looked for.
    assert!(platform.window(|| panic!("not the marquee")).is_err());
    assert_eq!(windows.get(), 1);
    // The marquee, on a desktop without layers.
    assert!(for_marquee(|| platform.window(|| None)).is_err());
    assert_eq!(windows.get(), 2);
    // A platform that never asks leaves nothing behind for the next window.
    for_marquee(|| ());
    assert!(platform.window(|| panic!("not the marquee")).is_err());
    assert_eq!(windows.get(), 3);
}

#[test]
fn the_platform_is_only_wrapped_where_layers_can_exist() {
    assert!(super::wants_platform(true, false));
    assert!(!super::wants_platform(false, false), "X11");
    assert!(!super::wants_platform(true, true), "SLINT_BACKEND");
}

#[test]
fn other_windows_are_left_alone() {
    i_slint_backend_testing::init_no_event_loop();
    let win = for_marquee(crate::MarqueeWindow::new).unwrap();
    assert!(!is_layered(win.window()));
    assert!(!has_failed(win.window()));
    assert!(!place(win.window(), &monitor(SECOND)));
    assert!(!on_touch(win.window(), |_, _, _, _| {}));
}

#[test]
fn the_marquee_draws_and_moves_as_a_layer_surface() {
    in_its_own_process("rendering");
}

#[test]
fn a_compositor_that_refuses_the_surface_gets_a_regular_window() {
    in_its_own_process("refusal");
}

/// Slint sets up its platform once per process, and Mesa reads its environment
/// once. So this runs an ignored test in a process of its own, with Mesa's
/// software renderer and without a display to find by accident.
fn in_its_own_process(test: &str) {
    let test = format!("layer_shell::tests::{test}");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", "--nocapture", &test])
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("DISPLAY")
        .env_remove("SLINT_SCALE_FACTOR")
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{text}");
    if let Some(why) = text.lines().find(|l| l.contains("skipped:")) {
        eprintln!("{why}");
    }
}

type Task = Box<dyn FnOnce() + Send>;

/// An event loop the test turns by hand.
struct Loop(mpsc::Sender<Task>);

impl EventLoopProxy for Loop {
    fn quit_event_loop(&self) -> Result<(), slint::EventLoopError> {
        Ok(())
    }
    fn invoke_from_event_loop(&self, task: Task) -> Result<(), slint::EventLoopError> {
        self.0
            .send(task)
            .map_err(|_| slint::EventLoopError::EventLoopTerminated)
    }
}

struct TestPlatform(mpsc::Sender<Task>);

impl Platform for TestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Err(PlatformError::Other("expected a layer surface".into()))
    }
    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        Some(Box::new(Loop(self.0.clone())))
    }
}

/// Slint on the mock compositor, and what its event loop is to run.
fn start_slint() -> Option<(Compositor, mpsc::Receiver<Task>)> {
    let (compositor, session) = connect(&[MAIN, SECOND], true)?;
    let (tx, tasks) = mpsc::channel();
    slint::platform::set_platform(Box::new(LauncherPlatform {
        inner: TestPlatform(tx),
    }))
    .unwrap();
    if let Err(e) = use_session(session.unwrap()) {
        eprintln!("skipped: {e}");
        return None;
    }
    Some((compositor, tasks))
}

#[test]
#[ignore = "needs a process of its own; a_compositor_that_refuses_the_surface_gets_a_regular_window runs it"]
fn refusal() {
    let Some((compositor, tasks)) = start_slint() else {
        return;
    };
    let turn_until = |what: &str, ready: &dyn Fn() -> bool| {
        wait_for(what, || {
            slint::platform::update_timers_and_animations();
            while let Ok(task) = tasks.try_recv() {
                task();
            }
            ready()
        });
    };
    let win = for_marquee(crate::MarqueeWindow::new).unwrap();
    win.window()
        .on_close_requested(|| panic!("nobody asked to exit"));
    place(win.window(), &monitor(SECOND));
    win.show().unwrap();
    // Closed instead of configured.
    compositor.run(|s, _| s.close());
    turn_until("loss of the surface", &|| {
        compositor.run(|s, _| s.role.is_none())
    });
    // Not decided yet: the monitor may be about to go.
    assert!(!place(win.window(), &monitor(SECOND)));
    assert!(!has_failed(win.window()));
    assert!(compositor.run(|s, _| s.role.is_none()));
    turn_until("failure", &|| has_failed(win.window()));
    assert!(for_marquee(crate::MarqueeWindow::new).is_err());
}

#[test]
#[ignore = "needs a process of its own; the_marquee_draws_and_moves_as_a_layer_surface runs it"]
fn rendering() {
    let Some((compositor, tasks)) = start_slint() else {
        return;
    };
    let turn = || {
        slint::platform::update_timers_and_animations();
        while let Ok(task) = tasks.try_recv() {
            task();
        }
    };
    let turn_until = |what: &str, ready: &dyn Fn() -> bool| {
        wait_for(what, || {
            turn();
            ready()
        });
    };
    let frames = || compositor.run(|s, _| s.frames);
    let up_on = |name: &'static str| {
        compositor.run(move |s, _| s.role.as_ref().is_some_and(|r| r.output == name))
    };
    // Until nothing moves, the way a compositor would.
    let settle = || {
        let mut quiet = 0;
        wait_for("rest", || {
            turn();
            let waiting = compositor.run(|s, _| s.finish_frame());
            quiet = if waiting == 0 { quiet + 1 } else { 0 };
            quiet > 50
        });
    };

    let win = for_marquee(crate::MarqueeWindow::new).unwrap();
    assert!(is_layered(win.window()));
    let touches = Rc::new(RefCell::new(Vec::new()));
    on_touch(win.window(), {
        let touches = touches.clone();
        move |id, phase, x, y| touches.borrow_mut().push((id, phase, x, y))
    });
    // The monitor is chosen before the window is shown.
    assert!(place(win.window(), &monitor(SECOND)));
    assert!(!up_on("HDMI-A-1"));
    win.show().unwrap();
    assert!(up_on("HDMI-A-1"));
    turn();
    assert_eq!(frames(), 0, "nothing to draw to before it is configured");

    // 1920x1080 at 125%.
    compositor.run(|s, _| {
        s.preferred_scale(150);
        s.configure(1536, 864)
    });
    turn_until("first frame", &|| frames() == 1);
    let size = win.window().size();
    assert_eq!((size.width, size.height), (1920, 1080));
    assert_eq!(win.window().scale_factor(), 1.25);
    let frame = compositor.run(|s, _| s.frame.clone().unwrap());
    assert_eq!(frame.size, (1920, 1080));
    let colours: std::collections::HashSet<_> = frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| &p[..3])
        .collect();
    assert!(colours.len() > 10, "drew {} colours", colours.len());
    if let Some(path) = std::env::var_os("MARQUEE_TEST_FRAME") {
        let rgb = frame.pixels.as_chunks::<4>().0.iter();
        let rgb = rgb.flat_map(|p| [p[2], p[1], p[0]]).collect();
        image::RgbImage::from_raw(1920, 1080, rgb)
            .unwrap()
            .save(path)
            .unwrap();
    }

    // No second frame before the compositor asks, however much changes.
    for i in 0..20 {
        win.set_clock_text(format!("12:{i}").into());
        turn();
    }
    assert_eq!(frames(), 1);
    settle();
    let before = frames();
    assert!(before > 1);
    win.set_clock_text("13:00".into());
    turn_until("frame for a change", &|| frames() == before + 1);
    settle();
    let idle = frames();
    for _ in 0..50 {
        turn();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(frames(), idle, "draws while nothing happens");

    // A new size is drawn at once, though the frame before is still waiting
    // for its callback.
    let turns = || {
        for _ in 0..50 {
            turn();
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    win.set_clock_text("13:01".into());
    turn_until("frame for a change", &|| frames() == idle + 1);
    let serial = compositor.run(|s, _| s.configure(1280, 720));
    turn_until("frame for the new size", &|| frames() == idle + 2);
    compositor.run(move |s, _| {
        assert_eq!(s.role.as_ref().unwrap().acked, Some(serial));
        assert_eq!(s.frame.as_ref().unwrap().size, (1600, 900));
    });
    // That callback turns up after all. It is not the one to go by.
    win.set_clock_text("13:02".into());
    compositor.run(|s, _| s.finish_oldest_frame());
    turns();
    assert_eq!(frames(), idle + 2, "two frames for one callback");
    compositor.run(|s, _| s.finish_oldest_frame());
    turn_until("frame for the change", &|| frames() == idle + 3);
    settle();
    compositor.run(|s, _| s.configure(1536, 864));
    turn_until("frame for the old size", &|| {
        compositor.run(|s, _| s.frame.as_ref().unwrap().size == (1920, 1080))
    });
    settle();

    // Fingers land in Slint's logical pixels.
    compositor.run(|s, _| {
        s.touch_down(5, 768.0, 432.0);
        s.touch_up(5);
    });
    turn_until("touch", &|| touches.borrow().len() == 2);
    assert_eq!(
        touches.take(),
        [
            (5, TouchPhase::Started, 768.0, 432.0),
            (5, TouchPhase::Ended, 768.0, 432.0)
        ]
    );

    // And through the bridge they press what is under them, as the mouse does.
    let toggles = Rc::new(Cell::new(0));
    win.on_search_toggled({
        let toggles = toggles.clone();
        move |_| toggles.set(toggles.get() + 1)
    });
    let bridge = crate::touchbridge::Bridge::create();
    bridge.update(true, None, None, Some(win.as_weak()), false);
    assert!(crate::touchbridge::install_grid_window(&win, &bridge));
    // The clock pushes the button aside.
    win.set_clock_text("".into());
    settle();
    let (x, y) = (1802.0 / 1.25, 62.0 / 1.25);
    compositor.run(move |s, _| {
        s.touch_down(0, x, y);
        s.touch_up(0);
    });
    turn_until("tap on search", &|| toggles.get() == 1);
    compositor.run(move |s, _| {
        s.pointer_enter(x, y);
        s.pointer_click(0x110);
        s.pointer_leave();
    });
    turn_until("click on search", &|| toggles.get() == 2);
    // Two fingers on the bare grid pinch.
    let pinched = Rc::new(Cell::new(0.0));
    win.on_tile_scale_pinched({
        let pinched = pinched.clone();
        move |factor| pinched.set(factor)
    });
    compositor.run(|s, _| {
        s.touch_down(0, 600.0, 300.0);
        s.touch_down(1, 700.0, 300.0);
        s.touch_motion(1, 800.0, 300.0);
        s.touch_up(1);
        s.touch_up(0);
    });
    turn_until("pinch", &|| pinched.get() == 2.0);
    on_touch(win.window(), {
        let touches = touches.clone();
        move |id, phase, x, y| touches.borrow_mut().push((id, phase, x, y))
    });

    // Asking again for the monitor it is on changes nothing; another replaces
    // the surface and lets go of what was held.
    assert!(place(win.window(), &monitor(SECOND)));
    let commits = compositor.run(|s, _| s.commits);
    compositor.run(|s, _| s.touch_down(6, 1.0, 1.0));
    turn_until("touch", &|| touches.borrow().len() == 1);
    assert!(place(win.window(), &monitor(MAIN)));
    assert_eq!(touches.take()[1].1, TouchPhase::Cancelled);
    assert!(up_on("DP-1"));
    assert!(compositor.run(|s, _| s.commits) > commits);
    let before = frames();
    compositor.run(|s, _| s.configure(2560, 1440));
    turn_until("frame on the other monitor", &|| frames() > before);
    let frame = compositor.run(|s, _| s.frame.clone().unwrap());
    assert_eq!(frame.size, (2560, 1440));
    assert_eq!(win.window().scale_factor(), 1.0);

    // Switched off and on again.
    win.hide().unwrap();
    assert!(compositor.run(|s, _| s.role.is_none()));
    win.set_clock_text("14:00".into());
    turn();
    assert!(place(win.window(), &monitor(SECOND)));
    win.show().unwrap();
    assert!(up_on("HDMI-A-1"));
    let before = frames();
    compositor.run(|s, _| s.configure(1920, 1080));
    turn_until("frame after coming back", &|| frames() > before);

    // Unplugged: the surface goes, nobody is asked to exit, and it is back
    // with the monitor.
    let closes = Rc::new(Cell::new(0));
    win.window().on_close_requested({
        let closes = closes.clone();
        move || {
            closes.set(closes.get() + 1);
            slint::CloseRequestResponse::KeepWindowShown
        }
    });
    compositor.run(|s, handle| {
        s.close();
        s.unplug(handle, "HDMI-A-1");
    });
    turn_until("loss of the surface", &|| {
        compositor.run(|s, _| s.role.is_none())
    });
    let later = Instant::now() + Duration::from_millis(700);
    turn_until("grace period", &|| Instant::now() > later);
    assert_eq!(closes.get(), 0);
    assert!(!place(win.window(), &monitor(SECOND)));
    compositor.run(|s, handle| s.plug(handle, SECOND));
    turn_until("return of the monitor", &|| {
        place(win.window(), &monitor(SECOND))
    });
    let before = frames();
    compositor.run(|s, _| s.configure(1920, 1080));
    turn_until("frame after the hotplug", &|| frames() > before);

    // Closed with the monitor still there, as when it is turned: it stays away
    // for a moment, whoever asks, and comes back without being asked.
    let close = || {
        let closed = Instant::now();
        compositor.run(|s, _| s.close());
        turn_until("loss of the surface", &|| {
            compositor.run(|s, _| s.role.is_none())
        });
        while closed.elapsed() < Duration::from_millis(300) {
            assert!(!place(win.window(), &monitor(SECOND)));
            turn();
        }
        assert!(compositor.run(|s, _| s.role.is_none()), "back too early");
    };
    for _ in 0..2 {
        close();
        turn_until("return of the surface", &|| up_on("HDMI-A-1"));
        let before = frames();
        compositor.run(|s, _| s.configure(1920, 1080));
        turn_until("frame after the return", &|| frames() > before);
    }

    // Once more and it isn't wanted: over to a regular window, for good.
    close();
    turn_until("failure", &|| has_failed(win.window()));
    assert_eq!(closes.get(), 0, "nobody asked to exit");
    assert!(!place(win.window(), &monitor(SECOND)));
    assert!(LayerShellWindow::create().is_none());
    win.hide().unwrap();
    drop(win);
    assert!(compositor.run(|s, _| s.role.is_none()));
    assert!(for_marquee(crate::MarqueeWindow::new).is_err());
}
