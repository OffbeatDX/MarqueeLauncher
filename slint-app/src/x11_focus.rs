//! Keeps the second screen from taking the keyboard on X11.
//!
//! ICCCM 4.1.7: a window whose WM_HINTS say `input = False`, and which doesn't
//! take part in WM_TAKE_FOCUS (winit's don't), is never given the focus by the
//! window manager, whether it is clicked, touched or newly shown.

use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::winit_030::WinitWindowAccessor;
use slint::ComponentHandle;
use std::cell::Cell;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt, PropMode};
use x11rb::wrapper::ConnectionExt as _;

/// `InputHint` in the flags of WM_HINTS: the `input` field counts.
const INPUT_HINT: u32 = 1;
/// flags, input, initial_state, icon_pixmap, icon_window, icon_x, icon_y,
/// icon_mask, window_group
const FIELDS: usize = 9;
/// Tries, one a frame, before the hint is given up on.
const MAX_FAILURES: u32 = 3;

/// WM_HINTS with `input = False`, keeping whatever else is there already.
fn without_input(current: &[u32]) -> [u32; FIELDS] {
    let mut hints = [0; FIELDS];
    for (hint, value) in hints.iter_mut().zip(current) {
        *hint = *value;
    }
    hints[0] |= INPUT_HINT;
    hints[1] = 0;
    hints
}

/// Mark each X11 window behind `win` before it is first mapped. Slint draws
/// a frame between creating an X11 window and showing it, which is when this
/// runs: any later, and showing the marquee could take a game's keyboard.
/// Does nothing for a window of another kind.
pub(crate) fn refuse(win: &crate::MarqueeWindow) {
    let weak = win.as_weak();
    let elsewhere = Cell::new(false);
    let done = Cell::new(None);
    let failures = Cell::new(0);
    let notifier = win.window().set_rendering_notifier(move |state, _| {
        if elsewhere.get() || !matches!(state, slint::RenderingState::BeforeRendering) {
            return;
        }
        let window = match weak.upgrade().and_then(|win| native(win.window())) {
            Some(Native::X11(window)) => window,
            Some(Native::Other) => {
                elsewhere.set(true);
                return;
            }
            None => return,
        };
        if done.get() == Some(window) || failures.get() >= MAX_FAILURES {
            return;
        }
        match set_hint(window) {
            Ok(()) => {
                done.set(Some(window));
                log::info!(target: "second-screen", "window 0x{window:x} refuses focus");
            }
            Err(e) => {
                failures.set(failures.get() + 1);
                log::warn!(
                    target: "second-screen",
                    "can't set WM_HINTS, touching the second screen may take focus: {e}"
                );
            }
        }
    });
    if let Some(e) = notifier.err().filter(|_| !crate::window_mode::is_wayland()) {
        log::warn!(target: "second-screen", "can't watch for the X11 window: {e}");
    }
}

#[derive(PartialEq, Eq, Debug)]
enum Native {
    X11(u32),
    /// Wayland's, which has no such hint. That doesn't change while we run.
    Other,
}

/// None while there is no native window.
fn native(window: &slint::Window) -> Option<Native> {
    window
        .with_winit_window(|w| kind(w.window_handle().ok()?.as_raw()))
        .flatten()
}

fn kind(handle: RawWindowHandle) -> Option<Native> {
    match handle {
        RawWindowHandle::Xlib(h) => u32::try_from(h.window).ok().map(Native::X11),
        RawWindowHandle::Xcb(h) => Some(Native::X11(h.window.get())),
        _ => Some(Native::Other),
    }
}

/// Over a connection of its own: properties may be set by any client, and
/// winit's is out of reach.
fn set_hint(window: u32) -> Result<(), Box<dyn std::error::Error>> {
    let (conn, _) = x11rb::connect(None)?;
    let hints = AtomEnum::WM_HINTS;
    let current = conn
        .get_property(false, window, hints, hints, 0, FIELDS as u32)?
        .reply()?;
    let current: Vec<u32> = current.value32().into_iter().flatten().collect();
    // Waits for the server, so the hint is there before winit maps the window.
    conn.change_property32(
        PropMode::REPLACE,
        window,
        hints,
        hints,
        &without_input(&current),
    )?
    .check()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_x11_windows_are_marked() {
        use slint::winit_030::winit::raw_window_handle::{
            WaylandWindowHandle, XcbWindowHandle, XlibWindowHandle,
        };
        let id = std::num::NonZeroU32::new(7).unwrap();
        let xlib = XlibWindowHandle::new(7);
        assert_eq!(kind(xlib.into()), Some(Native::X11(7)));
        assert_eq!(kind(XcbWindowHandle::new(id).into()), Some(Native::X11(7)));
        let wayland = WaylandWindowHandle::new(std::ptr::NonNull::dangling());
        assert_eq!(kind(wayland.into()), Some(Native::Other));
    }

    #[test]
    fn a_window_without_hints_gets_only_the_input_one() {
        assert_eq!(without_input(&[]), [1, 0, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn input_is_cleared_and_other_hints_survive() {
        // Input and state hints, input = True, NormalState; urgent on top.
        let current = [1 | 2 | 256, 1, 1, 0, 0, 0, 0, 0, 0x40_0001];
        assert_eq!(
            without_input(&current),
            [1 | 2 | 256, 0, 1, 0, 0, 0, 0, 0, 0x40_0001]
        );
        assert_eq!(
            without_input(&without_input(&current)),
            without_input(&current)
        );
    }

    #[test]
    fn old_short_and_overlong_properties_are_tolerated() {
        // Before X11R4 there was no window_group.
        assert_eq!(without_input(&[2, 1, 1]), [3, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(without_input(&[0; 12]), [1, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
}
