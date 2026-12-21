//! Interface sounds (an experiment; off by default): a soft tick as the
//! library rail moves, a confirm on launch, light open/close sounds for panels
//! and dialogs, a small error sound with error toasts, and a chime when the
//! session recap shows a milestone or a new longest session.
//!
//! - `synth.rs`: the sounds, synthesised from recipes (no audio files).
//! - `mixer.rs`: mixes overlapping sounds, with per-cue voice limits.
//! - `output.rs`: a dedicated thread opens the default output on demand and
//!   closes it when idle. Windows uses shared-mode WASAPI. Linux uses
//!   PipeWire or PulseAudio through `libpulse-simple`, with ALSA as a fallback.
//!
//! This file is the UI-thread side: it decides whether a sound plays at all.
//! Nothing plays while a game runs (from a successful launch until its exit
//! callback), during attract mode, or with the setting off. A launch plays its
//! sound and then tells the output to close the device as soon as that sound
//! has finished (or after [`LAUNCH_TAIL`] at most), without waiting for it: a
//! rhythm game may want the device exclusively, so the launcher must not hold
//! it. The next sound after the game exits reopens it.
//!
//! The calls are made from Rust where each event is handled (see the call
//! sites of [`tick`], [`play`], [`game_started`], [`game_ended`]), so to drop
//! the experiment: delete this module, `wiring/sounds.rs`, the `Sounds` global
//! and the two Settings slots, and the handful of one-line calls.

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
mod mixer;
mod output;
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
mod synth;

use std::cell::RefCell;
use std::time::{Duration, Instant};

/// A sound.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cue {
    /// Focus moved in the library rail. Alternates with `TickAlt`.
    Tick,
    TickAlt,
    /// A game launched.
    Launch,
    /// A panel or dialog opened.
    Open,
    /// A panel or dialog closed (Back).
    Close,
    /// An error toast.
    Error,
    /// The session recap shows a milestone or a new longest session.
    Chime,
}

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
impl Cue {
    pub const ALL: [Cue; 7] = [
        Cue::Tick,
        Cue::TickAlt,
        Cue::Launch,
        Cue::Open,
        Cue::Close,
        Cue::Error,
        Cue::Chime,
    ];

    fn index(self) -> usize {
        self as usize
    }

    /// Cues that share a voice limit: the two ticks are one sound.
    pub fn family(self) -> Cue {
        match self {
            Cue::TickAlt => Cue::Tick,
            c => c,
        }
    }

    /// How many of this family may sound at once (the oldest fades out).
    pub fn max_voices(self) -> usize {
        match self.family() {
            Cue::Launch | Cue::Chime => 1,
            _ => 2,
        }
    }
}

/// The volume choices in Settings: label and linear gain on top of each
/// recipe's own peak (about −9, −6, −3 and 0 dB).
pub const LEVELS: [(&str, f32); 4] = [
    ("Quiet", 0.35),
    ("Low", 0.5),
    ("Medium", 0.7),
    ("High", 1.0),
];

/// "Low": a first-time user should barely notice it.
pub const DEFAULT_LEVEL: u32 = 1;

pub fn level_gain(level: u32) -> f32 {
    LEVELS
        .get(level as usize)
        .or(LEVELS.get(DEFAULT_LEVEL as usize))
        .map_or(0.5, |l| l.1)
}

/// How long the launch sound may keep the device open after a launch. The
/// sound itself is shorter (see `synth.rs`); this is the hard cap.
const LAUNCH_TAIL: Duration = Duration::from_millis(900);

// ---- Tick rate limiting ---------------------------------------------------

/// Ticks closer together than this are dropped: a held direction or a fast
/// page-through repeats at up to ~20 a second, and at most ~25 ticks a second
/// still read as a ratchet.
const TICK_MIN_GAP: Duration = Duration::from_millis(40);
/// A tick within this long of the last one is part of a held direction...
const TICK_REPEAT_WINDOW: Duration = Duration::from_millis(150);
/// ...and plays softer, so a long scroll recedes behind the first step.
const TICK_REPEAT_GAIN: f32 = 0.7;

/// Admits focus ticks: rate-limited, softer while repeating, alternating
/// between the two tick variants. Pure (time is passed in) for the tests.
#[derive(Default)]
pub(crate) struct TickGate {
    last: Option<Instant>,
    alt: bool,
}

impl TickGate {
    pub(crate) fn admit(&mut self, now: Instant) -> Option<(Cue, f32)> {
        let since = self.last.map(|t| now.saturating_duration_since(t));
        if since.is_some_and(|d| d < TICK_MIN_GAP) {
            return None;
        }
        self.last = Some(now);
        let gain = if since.is_some_and(|d| d < TICK_REPEAT_WINDOW) {
            TICK_REPEAT_GAIN
        } else {
            1.0
        };
        self.alt = !self.alt;
        Some((if self.alt { Cue::Tick } else { Cue::TickAlt }, gain))
    }
}

// ---- The UI-thread side -----------------------------------------------------

#[derive(Default)]
struct Ui {
    enabled: bool,
    gain: f32,
    /// A game (or spice2x's config window) is running: nothing plays.
    game: bool,
    ticks: TickGate,
    /// The output thread, started at most once by the first sound or enable.
    out: Option<output::Output>,
    spawn_attempted: bool,
}

thread_local! {
    static UI: RefCell<Ui> = RefCell::new(Ui::default());
}

impl Ui {
    fn ensure_out(&mut self) {
        if self.out.is_none() && !self.spawn_attempted {
            self.spawn_attempted = true;
            self.out = output::Output::spawn();
        }
    }

    fn send(&mut self, cue: Cue, gain: f32) {
        self.ensure_out();
        if let Some(out) = &self.out {
            out.play(cue, gain * self.gain);
        }
    }

    fn may_play(&self) -> bool {
        self.enabled && self.gain > 0.0 && !self.game && !crate::attract::showing()
    }
}

/// Apply the Settings values (startup, reload, and the two controls). Turning
/// sounds off closes the device straight away.
pub fn configure(enabled: bool, level: u32) {
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        ui.enabled = enabled;
        ui.gain = level_gain(level);
        // Start the thread (it renders the sounds) ahead of the first one.
        // It opens no device until something plays.
        if enabled {
            ui.ensure_out();
        }
        if !enabled {
            if let Some(out) = &ui.out {
                out.close(Duration::ZERO);
            }
        }
    });
}

/// Play `cue`, if sounds are on and nothing forbids it.
pub fn play(cue: Cue) {
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        if ui.may_play() {
            ui.send(cue, 1.0);
        }
    });
}

/// Focus moved in the library rail by the user's own step (not attract
/// mode, a rebuild or the initial load, which set the index directly).
pub fn tick() {
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        if !ui.may_play() {
            return;
        }
        if let Some((cue, gain)) = ui.ticks.admit(Instant::now()) {
            ui.send(cue, gain);
        }
    });
}

/// A game (`play_sound`) or spice2x's config window started: play the launch
/// sound, then let go of the device as soon as it is done, and stay silent
/// until [`game_ended`]. Never waits.
pub fn game_started(play_sound: bool) {
    UI.with(|ui| {
        let mut ui = ui.borrow_mut();
        let tail = if play_sound && ui.may_play() {
            ui.send(Cue::Launch, 1.0);
            LAUNCH_TAIL
        } else {
            Duration::ZERO
        };
        ui.game = true;
        if let Some(out) = &ui.out {
            out.close(tail);
        }
    });
}

/// The game exited: sounds may play again (the device reopens on the next).
pub fn game_ended() {
    UI.with(|ui| ui.borrow_mut().game = false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_are_rate_limited_and_alternate() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut g = TickGate::default();
        // The first step: full level.
        assert_eq!(g.admit(at(0)), Some((Cue::Tick, 1.0)));
        // Too soon after it: dropped, and it doesn't push the window on.
        assert_eq!(g.admit(at(20)), None);
        assert_eq!(g.admit(at(39)), None);
        // A held direction at 20 a second: every one plays, softer, alternating.
        assert_eq!(g.admit(at(50)), Some((Cue::TickAlt, TICK_REPEAT_GAIN)));
        assert_eq!(g.admit(at(100)), Some((Cue::Tick, TICK_REPEAT_GAIN)));
        assert_eq!(g.admit(at(150)), Some((Cue::TickAlt, TICK_REPEAT_GAIN)));
        // A pause, then a single step again: full level.
        assert_eq!(g.admit(at(600)), Some((Cue::Tick, 1.0)));
    }

    #[test]
    fn a_very_fast_repeat_is_thinned_not_stacked() {
        let t0 = Instant::now();
        let mut g = TickGate::default();
        // 60 steps a second for a second.
        let played = (0..60)
            .filter(|i| g.admit(t0 + Duration::from_micros(i * 16_667)).is_some())
            .count();
        assert!((20..=25).contains(&played), "{played}");
    }

    #[test]
    fn levels_are_quiet_and_rise() {
        assert!(LEVELS.windows(2).all(|w| w[0].1 < w[1].1));
        assert!(LEVELS.iter().all(|l| l.1 <= 1.0));
        assert_eq!(level_gain(DEFAULT_LEVEL), 0.5);
        // A bad stored value falls back to the default, not to silence or full.
        assert_eq!(level_gain(99), level_gain(DEFAULT_LEVEL));
    }

    #[test]
    fn cue_indices_match_all() {
        for (i, c) in Cue::ALL.iter().enumerate() {
            assert_eq!(c.index(), i);
        }
    }
}
