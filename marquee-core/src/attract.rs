//! Attract mode core logic and timing state: after idle timeout, transitions
//! between `Off`, `Showing`, and `Waking`, tracking both system input clocks
//! and raw-HID gamepad activity so attract never starts under active browsing.

use std::cell::Cell;
use std::time::{Duration, Instant};

/// How often to check whether attract mode is due while it isn't showing.
pub const TICK: Duration = Duration::from_secs(1);
/// How often to look for input while the presentation shows (or is waking).
pub const WATCH: Duration = Duration::from_millis(150);
/// After input ends attract mode, input is still swallowed this long so a
/// waking mash cannot act on a screen the user hasn't seen yet.
pub const WAKE_GRACE: Duration = Duration::from_millis(350);
/// Each game's art keeps drifting this much longer than its step so motion
/// continues through the cross-fade.
pub const DRIFT_TAIL: Duration = Duration::from_secs(2);

/// Where attract mode is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// The library is up.
    Off,
    /// The presentation is on screen.
    Showing,
    /// Ended by input at this instant: library is fading back in, input swallowed
    /// until `WAKE_GRACE` elapses.
    Waking(Instant),
}

thread_local! {
    /// The current phase and the idle threshold it was entered with (for `showing`).
    static RUN: Cell<(Phase, Duration)> = const { Cell::new((Phase::Off, Duration::ZERO)) };
}

pub fn phase() -> Phase {
    RUN.with(|r| r.get().0)
}

pub fn set_state(next: Phase, idle_after: Duration) {
    RUN.with(|r| r.set((next, idle_after)));
}

#[cfg(not(windows))]
mod non_win_idle {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::OnceLock;
    use std::time::Instant;

    static LAST_INPUT: AtomicU64 = AtomicU64::new(0);

    fn mono_ms() -> u64 {
        static BASE: OnceLock<Instant> = OnceLock::new();
        BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
    }

    pub fn note() {
        LAST_INPUT.store(mono_ms(), Ordering::Relaxed);
    }

    pub fn elapsed_ms() -> u64 {
        mono_ms().saturating_sub(LAST_INPUT.load(Ordering::Relaxed))
    }
}

/// Call when the main window receives keyboard or pointer activity on non-Windows
/// platforms (which lack a portable global `GetLastInputInfo`).
#[cfg(not(windows))]
pub fn note_window_input() {
    non_win_idle::note();
}

#[cfg(windows)]
pub fn note_window_input() {}

/// Attract mode is showing and nobody has touched anything since.
pub fn showing() -> bool {
    let (phase, after) = RUN.with(|r| r.get());
    phase == Phase::Showing
        && attract_due(system_idle(), crate::gamepad::since_last_activity(), after)
}

/// Keyboard, mouse, touch, or controller input within the last `within`.
pub fn input_within(within: Duration) -> bool {
    system_idle().is_some_and(|d| d < within)
        || crate::gamepad::since_last_activity().is_some_and(|d| d < within)
}

/// What an input does in `phase`: the next phase and whether the event should
/// be swallowed.
pub fn on_input(phase: Phase, now: Instant) -> (Phase, bool) {
    match phase {
        Phase::Off => (Phase::Off, false),
        Phase::Showing => (Phase::Waking(now), true),
        Phase::Waking(at) if now.saturating_duration_since(at) < WAKE_GRACE => (phase, true),
        Phase::Waking(_) => (Phase::Off, false),
    }
}

/// Next phase after a timer tick. `can_show`: attract is enabled, nothing
/// blocks it, and the library is non-empty. `due`: both system and gamepad
/// inputs have been idle for `idle_after`.
pub fn advance(phase: Phase, can_show: bool, due: bool, now: Instant) -> Phase {
    match phase {
        Phase::Off if can_show && due => Phase::Showing,
        Phase::Off => Phase::Off,
        Phase::Showing if !can_show => Phase::Off,
        Phase::Showing if !due => Phase::Waking(now),
        Phase::Showing => Phase::Showing,
        Phase::Waking(at) if now.saturating_duration_since(at) >= WAKE_GRACE => Phase::Off,
        Phase::Waking(_) => phase,
    }
}

/// True when both the system input clock and gamepad clock have been idle for at
/// least `idle_after`. `None` from `system_idle` prevents attract from starting.
pub fn attract_due(
    system: Option<Duration>,
    since_pad: Option<Duration>,
    idle_after: Duration,
) -> bool {
    let Some(system) = system else { return false };
    let idle = since_pad.map_or(system, |pad| pad.min(system));
    idle >= idle_after
}

/// Reset the display's idle timer once, as real input would.
#[cfg(windows)]
pub fn keep_display_awake() {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };
    // SAFETY: Takes flags only; no pointers or state are handed over.
    unsafe {
        SetThreadExecutionState(ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED);
    }
}

#[cfg(not(windows))]
pub fn keep_display_awake() {}

/// Pick the next index in shuffled attract order, regenerating without an
/// immediate repeat when the order is exhausted or the library size changes.
pub fn next_shuffled(
    order: &mut Vec<i32>,
    pos: &mut usize,
    n: i32,
    current: i32,
    seed: u64,
) -> i32 {
    let n_us = n.max(0) as usize;
    if order.len() != n_us || *pos >= order.len() {
        *order = (0..n).collect();
        crate::shuffle::shuffle(order, seed);
        if n > 1 && order[0] == current {
            order.swap(0, n_us / 2);
        }
        *pos = 0;
    }
    let r = order[*pos];
    *pos += 1;
    r
}

#[cfg(windows)]
pub fn system_idle() -> Option<Duration> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    // SAFETY: `LASTINPUTINFO` is initialized with `cbSize` as required and borrowed
    // only for `GetLastInputInfo`; `GetTickCount` has no preconditions.
    unsafe {
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if GetLastInputInfo(&mut info) == 0 {
            return None;
        }
        let elapsed_ms = GetTickCount().wrapping_sub(info.dwTime);
        Some(Duration::from_millis(elapsed_ms as u64))
    }
}

#[cfg(not(windows))]
pub fn system_idle() -> Option<Duration> {
    Some(Duration::from_millis(non_win_idle::elapsed_ms()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const AFTER: Duration = Duration::from_secs(60);
    fn s(secs: u64) -> Option<Duration> {
        Some(Duration::from_secs(secs))
    }

    #[test]
    fn attract_waits_for_both_keyboard_and_pad_to_go_quiet() {
        assert!(!attract_due(s(600), s(5), AFTER));
        assert!(attract_due(s(600), s(90), AFTER));
        assert!(!attract_due(s(5), s(600), AFTER));
        assert!(attract_due(s(60), None, AFTER));
        assert!(!attract_due(s(59), None, AFTER));
    }

    #[test]
    fn attract_never_starts_without_a_system_idle_reading() {
        assert!(!attract_due(None, s(600), AFTER));
        assert!(!attract_due(None, None, AFTER));
    }

    #[test]
    fn full_cycle_covers_every_index_once() {
        let n = 8;
        let mut order = Vec::new();
        let mut pos = 0usize;
        let mut seen = Vec::new();
        for _ in 0..n {
            seen.push(next_shuffled(&mut order, &mut pos, n, -1, 42));
        }
        seen.sort();
        assert_eq!(seen, (0..n).collect::<Vec<_>>());
    }

    #[test]
    fn never_repeats_consecutively_across_cycles() {
        let n = 6;
        let mut order = Vec::new();
        let mut pos = 0usize;
        let mut current = 0;
        for step in 0..100 {
            let next = next_shuffled(&mut order, &mut pos, n, current, 7 + step);
            assert_ne!(next, current, "repeat at step {step}");
            current = next;
        }
    }

    #[test]
    fn stale_order_regenerates_on_size_change() {
        let mut order = Vec::new();
        let mut pos = 0usize;
        let _ = next_shuffled(&mut order, &mut pos, 4, -1, 1);
        assert_eq!(order.len(), 4);
        let r = next_shuffled(&mut order, &mut pos, 2, -1, 1);
        assert_eq!(order.len(), 2);
        assert!(r < 2);
    }

    const MS: Duration = Duration::from_millis(1);

    #[test]
    fn the_input_that_ends_attract_is_swallowed() {
        let t0 = Instant::now();
        let (next, swallow) = on_input(Phase::Showing, t0);
        assert!(swallow, "the waking press must not act");
        assert_eq!(next, Phase::Waking(t0));
    }

    #[test]
    fn input_while_the_library_fades_back_is_swallowed_then_passes() {
        let t0 = Instant::now();
        let waking = Phase::Waking(t0);
        assert_eq!(on_input(waking, t0 + 100 * MS), (waking, true));
        assert_eq!(on_input(waking, t0 + WAKE_GRACE - MS), (waking, true));
        assert_eq!(on_input(waking, t0 + WAKE_GRACE), (Phase::Off, false));
    }

    #[test]
    fn input_outside_attract_is_untouched() {
        assert_eq!(on_input(Phase::Off, Instant::now()), (Phase::Off, false));
    }

    #[test]
    fn attract_starts_only_when_due_and_allowed() {
        let t0 = Instant::now();
        assert_eq!(advance(Phase::Off, true, true, t0), Phase::Showing);
        assert_eq!(advance(Phase::Off, true, false, t0), Phase::Off);
        assert_eq!(advance(Phase::Off, false, true, t0), Phase::Off);
    }

    #[test]
    fn input_the_window_did_not_see_wakes_the_presentation() {
        let t0 = Instant::now();
        assert_eq!(advance(Phase::Showing, true, false, t0), Phase::Waking(t0));
        assert_eq!(advance(Phase::Showing, true, true, t0), Phase::Showing);
    }

    #[test]
    fn something_taking_over_ends_the_presentation_at_once() {
        let t0 = Instant::now();
        assert_eq!(advance(Phase::Showing, false, true, t0), Phase::Off);
    }

    #[test]
    fn waking_settles_back_to_off_after_the_grace() {
        let t0 = Instant::now();
        let waking = Phase::Waking(t0);
        assert_eq!(advance(waking, true, false, t0 + 150 * MS), waking);
        assert_eq!(advance(waking, true, false, t0 + WAKE_GRACE), Phase::Off);
        assert_eq!(
            advance(Phase::Off, true, false, t0 + WAKE_GRACE),
            Phase::Off
        );
    }
}
