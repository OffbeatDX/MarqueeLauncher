//! Match desktop outputs to winit monitors for the launcher and marquee.
use crate::monitor::MonInfo;
use crate::AppWindow;
use slint::winit_030::{
    winit::{
        monitor::MonitorHandle,
        window::{Fullscreen, Window},
    },
    WinitWindowAccessor,
};
use slint::ComponentHandle;
use std::cell::Cell;

pub(super) fn primary(monitors: &[MonInfo]) -> Option<&MonInfo> {
    monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.first())
}

// Slint can create the native window after apply(), both at startup and after
// a Wayland hide/show. Keep the desktop snapshot out of the rendering loop.
struct PrimaryRequest {
    app: slint::Weak<AppWindow>,
    monitor: Option<MonInfo>,
}

thread_local! {
    static PENDING: Cell<Option<PrimaryRequest>> = const { Cell::new(None) };
}

pub(super) fn request_primary(app: &AppWindow, monitor: Option<MonInfo>) {
    PENDING.set(Some(PrimaryRequest {
        app: app.as_weak(),
        monitor,
    }));
    ensure_primary_fullscreen();
}

pub(super) fn cancel_primary() {
    PENDING.set(None);
}

/// Consume the request once, so a later manual move sticks. X11 needs an
/// explicit monitor too: winit initially guesses it from the pointer.
pub(crate) fn ensure_primary_fullscreen() -> Option<slint::Weak<AppWindow>> {
    let request = PENDING.take()?;
    let app = request.app.upgrade()?;
    if !place_fullscreen(app.window(), request.monitor.as_ref()) {
        PENDING.set(Some(request));
        return None;
    }
    Some(request.app)
}

/// Send the output request before the first buffer is attached. Let KWin
/// configure the surface on that output before Slint presents a frame.
pub(crate) fn defer_first_frame() -> bool {
    let Some(app) = ensure_primary_fullscreen() else {
        return false;
    };
    if !super::is_wayland() {
        return false;
    }
    // A compositor may not send another resize, especially on equal-size
    // displays. Request a native redraw as Slint still has one pending.
    slint::Timer::single_shot(std::time::Duration::from_millis(50), move || {
        if let Some(app) = app.upgrade() {
            app.window().with_winit_window(|w| w.request_redraw());
        }
    });
    true
}

pub(crate) fn place_fullscreen(window: &slint::Window, target: Option<&MonInfo>) -> bool {
    window
        .with_winit_window(|ww| {
            let handle = match target {
                Some(monitor) => matching_output(ww, monitor),
                None => fallback_monitor(ww),
            }?;
            fullscreen_on(ww, handle);
            Some(())
        })
        .flatten()
        .is_some()
}

// Wayland output names survive scaling and rotation. Some backends include the
// connector in a longer label. Match a whole token so DP-1 can't select DP-10.
// The marquee's layer surface picks its wl_output by the same rules.
pub(crate) fn matching_monitor<T>(
    target: &MonInfo,
    candidates: impl IntoIterator<Item = T>,
    describe: impl Fn(&T) -> (String, i32, i32, u32, u32),
) -> Option<T> {
    candidates
        .into_iter()
        .filter_map(|candidate| {
            let (name, x, y, width, height) = describe(&candidate);
            let rank = if !target.name.is_empty() && name == target.name {
                0
            } else if !target.name.is_empty()
                && name
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
                    .any(|part| part.eq_ignore_ascii_case(&target.name))
            {
                1
            } else if (width, height) == (target.width as u32, target.height as u32) {
                if (x, y) == (target.left, target.top) {
                    2
                } else {
                    3
                }
            } else {
                return None;
            };
            Some((rank, candidate))
        })
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, candidate)| candidate)
}

pub(super) fn fallback_monitor(window: &Window) -> Option<MonitorHandle> {
    window
        .primary_monitor()
        .or_else(|| window.current_monitor())
}

fn matching_output(window: &Window, target: &MonInfo) -> Option<MonitorHandle> {
    matching_monitor(target, window.available_monitors(), |monitor| {
        let pos = monitor.position();
        let size = monitor.size();
        (
            monitor.name().unwrap_or_default(),
            pos.x,
            pos.y,
            size.width,
            size.height,
        )
    })
}

// KWin can ignore a new target while the window is already fullscreen.
fn fullscreen_on(window: &Window, output: MonitorHandle) {
    if super::is_wayland() && window.fullscreen().is_some() {
        window.set_fullscreen(None);
    }
    window.set_fullscreen(Some(Fullscreen::Borderless(Some(output))));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_fullscreen_waits_for_a_native_window_and_can_be_cancelled() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        request_primary(&app, None);
        assert!(!defer_first_frame(), "no native window to place yet");
        let request = PENDING.take().expect("keep the request until placement");
        PENDING.set(Some(request));
        cancel_primary();
        assert!(PENDING.take().is_none());
    }

    #[test]
    fn primary_prefers_the_desktop_choice_then_the_first_output() {
        let mut monitors = [
            MonInfo {
                name: "HDMI-A-1".into(),
                left: 0,
                top: 0,
                width: 1920,
                height: 1080,
                primary: false,
                hmonitor: 1,
            },
            MonInfo {
                name: "DP-1".into(),
                left: 1920,
                top: 0,
                width: 1920,
                height: 1080,
                primary: true,
                hmonitor: 2,
            },
        ];
        assert_eq!(primary(&monitors), Some(&monitors[1]));
        monitors[1].primary = false;
        assert_eq!(primary(&monitors), Some(&monitors[0]));
        assert_eq!(primary(&[]), None);
    }

    #[test]
    fn wayland_prefers_output_name_then_connector_then_geometry() {
        let target = MonInfo {
            name: "DP-1".into(),
            left: -1920,
            top: 0,
            width: 1920,
            height: 1080,
            primary: false,
            hmonitor: 2,
        };
        let candidates = [
            ("DP-10", 0, 0, 2560, 1440),
            ("", 0, 0, 1920, 1080),
            ("eDP-1", -1920, 0, 1920, 1080),
            ("Panel (dp-1)", -960, 0, 960, 540),
            ("DP-1", -1280, 0, 1280, 720),
        ];
        let choose = |count| {
            matching_monitor(&target, 0..count, |&i| {
                let (name, x, y, w, h) = candidates[i];
                (name.to_owned(), x, y, w, h)
            })
        };
        assert_eq!(choose(1), None);
        assert_eq!(choose(2), Some(1));
        assert_eq!(choose(3), Some(2));
        assert_eq!(choose(4), Some(3));
        assert_eq!(choose(5), Some(4));
    }
}
