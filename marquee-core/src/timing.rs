//! 1 ms system timer resolution, held only while someone is using the launcher.
//!
//! The one thing in the launcher that needs it is the gamepad thread's
//! held-direction autorepeat, which paces itself with `std::thread::sleep` of
//! up to 16 ms (gamepad/mod.rs). At the default ~15.6 ms resolution those
//! sleeps round up to the next tick, so a carousel scroll held on the pad
//! (80 ms steps at full speed) would stutter. Slint's timers don't need it:
//! winit waits for its next timer with a high-resolution waitable timer of
//! its own, and painting is paced by the swap chain.
//!
//! A raised resolution costs power for as long as it is held, and is no
//! business of the launcher's while a game runs (the game sets its own), so
//! it is held only while the launcher is in front with no game running.

use std::cell::Cell;

thread_local! {
    static FINE: Cell<bool> = const { Cell::new(false) };
}

/// Hold (`true`) or release 1 ms timer resolution; repeated calls with the
/// same value do nothing. Event-loop thread only, so begin/end always pair.
pub fn set_fine(on: bool) {
    if FINE.with(|f| f.replace(on)) != on {
        apply(on);
    }
}

#[cfg(windows)]
fn apply(on: bool) {
    use windows_sys::Win32::Media::{timeBeginPeriod, timeEndPeriod};
    // SAFETY: timeBeginPeriod/timeEndPeriod take a plain value and have no
    // memory-safety preconditions; set_fine keeps the two paired.
    unsafe {
        if on {
            timeBeginPeriod(1);
        } else {
            timeEndPeriod(1);
        }
    }
}

#[cfg(not(windows))]
fn apply(_on: bool) {}
