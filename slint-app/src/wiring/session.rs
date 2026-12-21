//! The main window while a game runs: out of the game's way.
//!
//! Once the launch intro has settled the window minimises, so the game has the
//! screen and the GPU to itself; when the game exits (or is stopped) it comes
//! back and takes the foreground, before the session recap or a crash relaunch
//! shows. The marquee window stays up throughout (see
//! [`touchbridge::minimize_alone`]): its stop button, faders and keypads are
//! what the player uses during a game.
//!
//! The minimise is once per session. If the launcher is brought back mid-game
//! (the taskbar, Alt-Tab, or starting the exe again, which restores it in
//! `main::single_instance`) it stays up, and its Stop button works as usual.
//!
//! Nothing here depends on the window being shown: Slint timers, change
//! handlers and `invoke_from_event_loop` hops are all driven by the event loop
//! (winit's `new_events`/user events), not by painting, so the exit callback
//! and playtime recording run the same while it is minimised.

#[cfg(windows)]
use crate::touchbridge;
use crate::AppWindow;
use marquee_core::session::{
    advance_session as advance, SessionEvent as Event, SessionStage as Stage,
};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::time::{Duration, Instant};

struct Session {
    stage: Stage,
    /// None while a script or Steam is still handing off to the game.
    started: Option<Instant>,
    paused: Option<Duration>,
    /// Dropped with the session, which stops it.
    _ticker: slint::Timer,
}

impl Session {
    fn elapsed(&self) -> Duration {
        self.paused
            .or_else(|| self.started.map(|at| at.elapsed()))
            .unwrap_or_default()
    }
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    // Wayland has no query for the compositor's minimized state.
    #[cfg(target_os = "linux")]
    static MAIN_MINIMIZED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn install(app: &AppWindow) {
    let app_weak = app.as_weak();
    app.on_intro_settled(move || {
        if let Some(app) = app_weak.upgrade() {
            step(&app, Event::Settled);
        }
    });
}

/// A game has started and the now-playing overlay is up. Not for spice2x
/// config mode, which never sets `running` and leaves the launcher as it is.
///
/// The session ticker runs from `started`, so its ticks land just after each
/// whole second of the session. It only touches the UI while the window is
/// on screen.
pub(crate) fn begin(app: &AppWindow) {
    app.set_return_to_game(false);
    // The game's now, not the launcher's (main.rs re-takes it after).
    crate::timing::set_fine(false);
    app.set_elapsed(0);
    let ticker = slint::Timer::default();
    let app_weak = app.as_weak();
    ticker.start(
        slint::TimerMode::Repeated,
        Duration::from_secs(1),
        move || {
            if let Some(app) = app_weak.upgrade() {
                step(&app, Event::Tick);
            }
        },
    );
    SESSION.with(|s| {
        *s.borrow_mut() = Some(Session {
            stage: Stage::Intro,
            started: None,
            paused: None,
            _ticker: ticker,
        })
    });
}

pub(crate) fn playing(started: Instant) {
    SESSION.with(|s| {
        if let Some(session) = s.borrow_mut().as_mut() {
            session.started = Some(started);
            session.paused = None;
        }
    });
}

pub(crate) fn pause(played: Duration) {
    SESSION.with(|s| {
        if let Some(session) = s.borrow_mut().as_mut() {
            session.paused = Some(played);
        }
    });
}

pub(crate) fn shutdown() {
    SESSION.with(|s| s.take());
}

/// Called once after confirmed exit or cancellation of a pending handoff.
pub(crate) fn end(app: &AppWindow) {
    crate::touchroute::game_ended();
    if SESSION.with(|s| s.take()).is_some() {
        bring_back(app);
    }
}

fn step(app: &AppWindow, event: Event) {
    let Some((minimise, elapsed)) = SESSION.with(|s| {
        let mut s = s.borrow_mut();
        let session = s.as_mut()?;
        // Keep the cancel control visible even if Steam takes foreground.
        let keep_visible = session.started.is_none() || crate::launcher_is_foreground();
        let (next, minimise) = advance(session.stage, event, keep_visible);
        session.stage = next;
        Some((minimise, session.elapsed()))
    }) else {
        return;
    };
    if event == Event::Tick && !is_main_minimized() && !app.window().is_minimized() {
        app.set_elapsed(elapsed_secs(elapsed));
    }
    // Outside the borrow: ShowWindow dispatches WM_SIZE into Slint right here.
    if minimise && app.get_running() {
        if app.get_pin_open() {
            app.set_return_to_game(true);
            return;
        }
        log::info!(target: "session", "intro settled; minimising the launcher");
        minimise_main(app);
    }
}

/// Whole seconds into the session, as the overlay shows them.
fn elapsed_secs(d: Duration) -> i32 {
    d.as_secs().min(i32::MAX as u64) as i32
}

/// Whole seconds elapsed in the active session, or `0` if none is running.
pub(crate) fn elapsed_secs_now() -> i32 {
    SESSION.with(|s| {
        s.borrow()
            .as_ref()
            .map_or(0, |sess| elapsed_secs(sess.elapsed()))
    })
}

#[cfg(windows)]
pub(super) fn minimise_main(_app: &AppWindow) {
    let hwnd = touchbridge::find_window(touchbridge::MAIN_WINDOW_TITLE);
    if !hwnd.is_null() {
        touchbridge::minimize_alone(hwnd);
    }
}

/// The windows minimise independently here, so the marquee stays visible.
#[cfg(not(windows))]
pub(super) fn minimise_main(app: &AppWindow) {
    #[cfg(target_os = "linux")]
    if crate::window_mode::is_wayland() {
        MAIN_MINIMIZED.set(true);
    }
    app.window().set_minimized(true);
}

pub(super) fn is_main_minimized() -> bool {
    #[cfg(target_os = "linux")]
    {
        MAIN_MINIMIZED.get()
    }
    #[cfg(not(target_os = "linux"))]
    false
}

#[cfg(target_os = "linux")]
pub(crate) fn main_focused(window: &slint::Window) {
    if MAIN_MINIMIZED.replace(false) && window.is_minimized() {
        // The user already restored it. Clear Slint's cached request too,
        // so the next game can minimize the window again.
        window.set_minimized(false);
    }
}

/// Restore the main window if it is minimised and make it the foreground
/// window, so the controller (which only acts while the launcher is in front)
/// drives it again straight away.
#[cfg(windows)]
fn bring_back(_app: &AppWindow) {
    use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
        SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    let hwnd = touchbridge::find_window(touchbridge::MAIN_WINDOW_TITLE);
    if hwnd.is_null() {
        return;
    }
    // SAFETY: Every call takes plain values and window/thread ids, which the
    // system validates (a stale hwnd just makes a call fail). The input queues
    // are attached only after AttachThreadInput succeeds, and detached again
    // before leaving the branch.
    unsafe {
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        if GetForegroundWindow() == hwnd {
            return;
        }
        if SetForegroundWindow(hwnd) != 0 && GetForegroundWindow() == hwnd {
            return;
        }
        // Refused by the foreground lock: with the game gone, whatever Windows
        // activated next (Explorer, say) owns the foreground. Joining its input
        // queue for the call lets the launcher take it, as the kiosk wants.
        let fg = GetForegroundWindow();
        let fg_thread = if fg.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        };
        let me = GetCurrentThreadId();
        if fg_thread != 0 && fg_thread != me && AttachThreadInput(me, fg_thread, 1) != 0 {
            BringWindowToTop(hwnd);
            SetForegroundWindow(hwnd);
            AttachThreadInput(me, fg_thread, 0);
        }
        if GetForegroundWindow() != hwnd {
            log::warn!(target: "session", "couldn't bring the launcher to the foreground");
        }
    }
}

#[cfg(not(windows))]
fn bring_back(app: &AppWindow) {
    restore_main(app);
}

#[cfg(target_os = "linux")]
fn needs_new_surface(was_minimized: bool, focused: bool) -> bool {
    was_minimized || !focused
}

/// Shared by game exit, a second launch and the marquee's close request.
pub(crate) fn restore_main(app: &AppWindow) {
    #[cfg(target_os = "linux")]
    let wayland = crate::window_mode::is_wayland();
    #[cfg(target_os = "linux")]
    if wayland {
        let was_minimized = MAIN_MINIMIZED.replace(false);
        if !needs_new_surface(was_minimized, crate::launcher_is_foreground()) {
            return;
        }
        // xdg_toplevel has no unminimize request. Slint drops just the native
        // window on hide and queues a fresh one on show. Reset its cached
        // minimized property while there's no native window to receive it.
        if let Err(e) = app.window().hide() {
            log::warn!(target: "session", "couldn't hide the launcher: {e}");
        }
    }

    app.window().set_minimized(false);
    #[cfg(not(windows))]
    if let Err(e) = app.window().show() {
        log::warn!(target: "session", "couldn't show the launcher: {e}");
    }
    #[cfg(target_os = "linux")]
    if wayland {
        crate::window_mode::apply(app, app.global::<crate::Prefs>().get_fullscreen());
    } else {
        use slint::winit_030::WinitWindowAccessor;
        app.window().with_winit_window(|w| w.focus_window());
    }
}

#[cfg(test)]
mod tests {
    use super::{advance, elapsed_secs, Event, Stage};
    use std::time::Duration;

    #[cfg(target_os = "linux")]
    #[test]
    fn wayland_preserves_a_launcher_already_restored_by_the_user() {
        assert!(!super::needs_new_surface(false, true));
        assert!(super::needs_new_surface(true, true));
        assert!(super::needs_new_surface(true, false));
        assert!(super::needs_new_surface(false, false));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn manual_focus_clears_the_minimize_request() {
        use slint::ComponentHandle;
        i_slint_backend_testing::init_no_event_loop();
        let app = crate::AppWindow::new().unwrap();
        super::MAIN_MINIMIZED.set(true);
        app.window().set_minimized(true);
        assert!(super::is_main_minimized());
        super::main_focused(app.window());
        assert!(!super::is_main_minimized());
        assert!(!app.window().is_minimized());
    }

    #[test]
    fn elapsed_counts_whole_seconds_from_the_launch() {
        assert_eq!(elapsed_secs(Duration::from_millis(999)), 0);
        assert_eq!(elapsed_secs(Duration::from_millis(61_004)), 61);
        assert_eq!(elapsed_secs(Duration::from_secs(u64::MAX)), i32::MAX);
    }

    #[test]
    fn minimises_when_the_intro_settles_behind_the_game() {
        assert_eq!(
            advance(Stage::Intro, Event::Settled, false),
            (Stage::Out, true)
        );
    }

    #[test]
    fn waits_while_the_launcher_still_has_the_foreground() {
        // The game hasn't come up yet: keep the window, check each second.
        assert_eq!(
            advance(Stage::Intro, Event::Settled, true),
            (Stage::Waiting, false)
        );
        assert_eq!(
            advance(Stage::Waiting, Event::Tick, true),
            (Stage::Waiting, false)
        );
        assert_eq!(
            advance(Stage::Waiting, Event::Tick, false),
            (Stage::Out, true)
        );
    }

    #[test]
    fn nothing_happens_during_the_intro() {
        assert_eq!(
            advance(Stage::Intro, Event::Tick, false),
            (Stage::Intro, false)
        );
    }

    #[test]
    fn minimises_once_so_a_window_brought_back_stays_up() {
        for fg in [false, true] {
            for ev in [Event::Settled, Event::Tick] {
                assert_eq!(advance(Stage::Out, ev, fg), (Stage::Out, false));
            }
        }
    }
}
