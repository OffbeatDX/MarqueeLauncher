//! The decisions behind the layer surface, free of Wayland, EGL and Slint
//! objects so they can be tested on their own.

use std::time::{Duration, Instant};

/// How many buffer pixels a surface unit takes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Scale {
    /// `wl_surface.set_buffer_scale`.
    Whole(u32),
    /// wp_fractional_scale_v1, in 120ths, shown through a viewport.
    Fractional(u32),
}

impl Scale {
    pub(super) fn factor(self) -> f32 {
        match self {
            Scale::Whole(n) => n as f32,
            Scale::Fractional(n) => n as f32 / 120.0,
        }
    }

    /// The buffer for a surface of this size, rounded half up as the
    /// fractional-scale protocol asks. Never empty: EGL refuses that.
    pub(super) fn buffer(self, (w, h): (u32, u32)) -> (u32, u32) {
        let px = |v: u32| {
            let v = u64::from(v);
            let px = match self {
                Scale::Whole(n) => v * u64::from(n),
                Scale::Fractional(n) => (v * u64::from(n) + 60) / 120,
            };
            u32::try_from(px).unwrap_or(u32::MAX).max(1)
        };
        (px(w), px(h))
    }
}

/// The compositor's most specific word on the scale wins. The output's own
/// whole number is all an old compositor offers, and all a new one has said
/// before the surface is on screen.
pub(super) fn choose_scale(fractional: Option<u32>, preferred: Option<i32>, output: i32) -> Scale {
    if let Some(n) = fractional.filter(|n| *n > 0) {
        return Scale::Fractional(n);
    }
    let whole = preferred.filter(|n| *n > 0).unwrap_or(output);
    Scale::Whole(u32::try_from(whole).unwrap_or(1).max(1))
}

/// Surface coordinates to Slint's logical ones. They only differ by the
/// rounding of the buffer, or by a SLINT_SCALE_FACTOR override.
pub(super) fn to_slint(
    (x, y): (f64, f64),
    surface: (u32, u32),
    buffer: (u32, u32),
    slint_scale: f32,
) -> (f32, f32) {
    let axis = |v: f64, surface: u32, buffer: u32| {
        let per_unit = f64::from(buffer) / f64::from(surface.max(1));
        (v * per_unit / f64::from(slint_scale.max(0.01))) as f32
    };
    (axis(x, surface.0, buffer.0), axis(y, surface.1, buffer.1))
}

/// Whether to draw with a pixel format rather than the best one so far, each
/// given by its samples and whether it has alpha. FemtoVG antialiases by
/// itself and the window is opaque, so alpha only decides between equals.
pub(super) fn better_config(new: (u8, bool), best: (u8, bool)) -> bool {
    new.0 < best.0 || (new.0 == best.0 && new.1 && !best.1)
}

/// Frame pacing: at most one draw is queued, and none while the compositor
/// hasn't asked for the next frame. A display that is asleep sends no frame
/// callbacks, so nothing is drawn for it.
///
/// Callbacks are numbered. A configure is answered with a frame at once, and
/// the callback of the frame before may then still arrive, or never.
#[derive(Default, Debug)]
pub(super) struct Pacer {
    configured: bool,
    dirty: bool,
    queued: bool,
    /// The callback the next frame has to wait for.
    waiting: Option<u32>,
    frames: u32,
}

impl Pacer {
    fn queue(&mut self) -> bool {
        let queue = self.configured && self.dirty && self.waiting.is_none() && !self.queued;
        self.queued |= queue;
        queue
    }

    /// Something changed. True if the caller has to queue a draw for it.
    pub(super) fn request(&mut self) -> bool {
        self.dirty = true;
        self.queue()
    }

    /// The surface has a new size, which only a frame drawn now puts into
    /// effect. It doesn't wait: the compositor may hold back the callback of
    /// the frame before until it has seen this one.
    pub(super) fn configured(&mut self) {
        self.configured = true;
        self.dirty = true;
        self.waiting = None;
    }

    /// A draw is running, queued or not. False if there is nothing (left) to draw.
    pub(super) fn begin(&mut self) -> bool {
        self.queued = false;
        let draw = self.configured && self.dirty && self.waiting.is_none();
        if draw {
            self.dirty = false;
        }
        draw
    }

    /// A frame is going out. The number to ask for its callback with.
    pub(super) fn presented(&mut self) -> u32 {
        self.frames = self.frames.wrapping_add(1);
        self.waiting = Some(self.frames);
        self.frames
    }

    /// The compositor is ready for the frame after `frame`. True to draw it.
    pub(super) fn frame_done(&mut self, frame: u32, animating: bool) -> bool {
        if self.waiting != Some(frame) {
            return false;
        }
        self.waiting = None;
        self.dirty |= animating;
        self.queue()
    }

    /// The surface is gone. A draw still queued for it finds nothing to do.
    pub(super) fn reset(&mut self) {
        *self = Self {
            queued: self.queued,
            frames: self.frames,
            ..Self::default()
        };
    }
}

/// What to do with the surface to get it where it belongs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Step {
    Keep,
    Create(u32),
    /// A layer surface can't change outputs: replace it.
    Move(u32),
    Destroy,
    /// Its monitor isn't there (yet).
    Wait,
}

/// `current` is the output the surface is on, `wanted` the one the chosen
/// monitor matches, both by registry name.
pub(super) fn next_step(visible: bool, current: Option<u32>, wanted: Option<u32>) -> Step {
    match (visible, current, wanted) {
        (false, Some(_), _) => Step::Destroy,
        (false, None, _) => Step::Keep,
        (true, Some(on), Some(want)) if on == want => Step::Keep,
        (true, Some(_), Some(want)) => Step::Move(want),
        (true, None, Some(want)) => Step::Create(want),
        // Monitor lists refresh at different times. Leave a surface that is
        // up alone rather than blink it over a name that doesn't match yet.
        (true, Some(_), None) => Step::Keep,
        (true, None, None) => Step::Wait,
    }
}

/// Whether to leave it to a winit window, with the monitor missing among the
/// outputs for this long. Once one has matched, a missing monitor is only
/// asleep or unplugged, and its surface comes back when it does. If none ever
/// has, this desktop names its monitors in a way we can't follow.
pub(super) fn gives_up(ever_matched: bool, missing: Duration) -> bool {
    !ever_matched && missing >= Duration::from_secs(5)
}

/// How long a surface the compositor closed stays closed. A monitor's surfaces
/// may be closed a moment before the monitor is announced as gone.
pub(super) const COOLDOWN: Duration = Duration::from_millis(500);
/// A close this long after the one before has nothing to do with it.
const UNRELATED: Duration = Duration::from_secs(10);
/// Closes in a row that amount to a refusal.
const MAX_CLOSES: u32 = 3;

/// Whether a surface may be opened again where the compositor closed one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Reopen {
    Now,
    /// Not until [`COOLDOWN`] is over.
    Later,
    /// This compositor won't have it.
    Never(&'static str),
}

struct Close {
    /// Registry name, which a monitor plugged in again doesn't get back.
    output: u32,
    configured: bool,
    at: Instant,
    /// How many there were in a row, this one included.
    count: u32,
}

/// The surfaces the compositor closed of its own accord. Nobody can have asked
/// for that, as they have no close button and no keyboard: it is the monitor
/// sleeping, rotating or leaving, or the compositor not wanting them.
#[derive(Default)]
pub(super) struct Closes(Option<Close>);

impl Closes {
    fn recent(&self, output: u32, now: Instant) -> Option<&Close> {
        let recent = |c: &&Close| c.output == output && now.duration_since(c.at) < UNRELATED;
        self.0.as_ref().filter(recent)
    }

    /// `configured` is whether the surface had got as far as having a size.
    pub(super) fn add(&mut self, output: u32, configured: bool, now: Instant) {
        let before = self.recent(output, now).map_or(0, |c| c.count);
        self.0 = Some(Close {
            output,
            configured,
            at: now,
            count: before + 1,
        });
    }

    /// For an output that is there.
    pub(super) fn reopen(&self, output: u32, now: Instant) -> Reopen {
        match self.recent(output, now) {
            None => Reopen::Now,
            Some(c) if now.duration_since(c.at) < COOLDOWN => Reopen::Later,
            Some(c) if !c.configured => Reopen::Never("the compositor closed it right away"),
            Some(c) if c.count >= MAX_CLOSES => Reopen::Never("the compositor keeps closing it"),
            Some(_) => Reopen::Now,
        }
    }
}

/// One wheel or touchpad frame, collected from the events that make it up.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub(super) struct Axis {
    /// Surface units, for touchpads.
    pub(super) pixels: (f64, f64),
    /// Wheel detents in 120ths.
    pub(super) steps: (i32, i32),
}

impl Axis {
    /// Slint scrolls the other way round, 60 pixels a detent as its winit
    /// backend does. None when nothing scrolled.
    pub(super) fn delta(self) -> Option<(f32, f32)> {
        let axis = |pixels: f64, steps: i32| {
            if steps != 0 {
                -(steps as f32) / 120.0 * 60.0
            } else {
                -pixels as f32
            }
        };
        let delta = (
            axis(self.pixels.0, self.steps.0),
            axis(self.pixels.1, self.steps.1),
        );
        (delta != (0.0, 0.0)).then_some(delta)
    }
}

pub(super) fn pointer_button(code: u32) -> slint::platform::PointerEventButton {
    use slint::platform::PointerEventButton as Button;
    // linux/input-event-codes.h: BTN_LEFT and up.
    match code {
        0x110 => Button::Left,
        0x111 => Button::Right,
        0x112 => Button::Middle,
        0x113 | 0x116 => Button::Back,
        0x114 | 0x115 => Button::Forward,
        _ => Button::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_most_specific_scale_wins_and_nonsense_is_ignored() {
        assert_eq!(choose_scale(Some(150), Some(2), 2), Scale::Fractional(150));
        assert_eq!(choose_scale(None, Some(3), 2), Scale::Whole(3));
        assert_eq!(choose_scale(None, None, 2), Scale::Whole(2));
        assert_eq!(choose_scale(Some(0), Some(0), 0), Scale::Whole(1));
        assert_eq!(choose_scale(None, None, -3), Scale::Whole(1));
    }

    #[test]
    fn buffers_round_half_up_and_are_never_empty() {
        assert_eq!(Scale::Whole(2).buffer((1280, 720)), (2560, 1440));
        assert_eq!(Scale::Fractional(150).buffer((1536, 864)), (1920, 1080));
        // 1.1: 1745 * 1.1 = 1919.5, 982 * 1.1 = 1080.2.
        assert_eq!(Scale::Fractional(132).buffer((1745, 982)), (1920, 1080));
        assert_eq!(Scale::Fractional(120).buffer((0, 0)), (1, 1));
        assert_eq!(
            Scale::Whole(u32::MAX).buffer((u32::MAX, 1)),
            (u32::MAX, u32::MAX)
        );
        assert_eq!(Scale::Fractional(150).factor(), 1.25);
    }

    #[test]
    fn touches_land_on_slints_logical_pixels() {
        // Matching scales: surface units are Slint's logical pixels.
        let at = to_slint((100.0, 50.5), (1280, 720), (2560, 1440), 2.0);
        assert_eq!(at, (100.0, 50.5));
        // A rounded buffer: the far edge of one is the far edge of the other.
        let (x, _) = to_slint((1745.0, 0.0), (1745, 982), (1920, 1080), 1.1);
        assert!((x - 1920.0 / 1.1).abs() < 0.001);
        // SLINT_SCALE_FACTOR=1 on a display at 2.
        let at = to_slint((100.0, 50.0), (1280, 720), (2560, 1440), 1.0);
        assert_eq!(at, (200.0, 100.0));
        // Before the first configure there is nothing to divide by.
        assert_eq!(to_slint((5.0, 5.0), (0, 0), (0, 0), 0.0), (0.0, 0.0));
    }

    #[test]
    fn fewer_samples_beat_alpha_which_breaks_ties() {
        assert!(better_config((0, false), (8, true)));
        assert!(!better_config((8, true), (0, false)));
        assert!(better_config((0, true), (0, false)));
        assert!(!better_config((0, false), (0, true)));
        assert!(!better_config((0, true), (0, true)), "the first one stays");
    }

    #[test]
    fn one_draw_per_frame_callback() {
        let mut p = Pacer::default();
        assert!(!p.request(), "no size yet");
        assert!(!p.begin());
        p.configured();
        assert!(p.begin());
        let frame = p.presented();
        assert!(!p.request(), "the compositor isn't ready");
        assert!(!p.begin());
        assert!(p.frame_done(frame, false), "the change in the meantime");
        assert!(!p.request(), "already queued");
        assert!(p.begin());
        let frame = p.presented();
        assert!(!p.frame_done(frame, false), "idle: nothing to draw");
        assert!(p.request());
    }

    #[test]
    fn animations_keep_frames_coming_only_while_they_run() {
        let mut p = Pacer::default();
        p.configured();
        assert!(p.begin());
        let frame = p.presented();
        assert!(p.frame_done(frame, true));
        assert!(p.begin());
        let frame = p.presented();
        assert!(!p.frame_done(frame, false));
        assert!(!p.begin());
    }

    #[test]
    fn a_draw_that_shows_nothing_waits_for_no_callback() {
        let mut p = Pacer::default();
        p.configured();
        assert!(p.begin());
        assert!(p.request());
    }

    #[test]
    fn a_configure_is_drawn_without_waiting_for_the_frame_before() {
        let mut p = Pacer::default();
        p.configured();
        assert!(p.begin());
        let stale = p.presented();
        p.configured();
        assert!(p.begin());
        let frame = p.presented();
        // The old callback turns up after all, with a change to draw.
        assert!(!p.request());
        assert!(!p.frame_done(stale, true));
        assert!(!p.begin(), "two frames for one callback");
        assert!(p.frame_done(frame, false));
        assert!(p.begin());
    }

    #[test]
    fn a_lost_surface_leaves_nothing_to_draw_or_wait_for() {
        let mut p = Pacer::default();
        p.configured();
        assert!(p.begin());
        let old = p.presented();
        assert!(p.frame_done(old, true));
        p.reset();
        assert!(!p.begin(), "the draw that was queued for it");
        p.configured();
        assert!(p.begin());
        assert_ne!(p.presented(), old, "numbers aren't used again");
        assert!(!p.frame_done(old, true));
    }

    #[test]
    fn the_surface_follows_its_monitor() {
        assert_eq!(next_step(true, None, Some(7)), Step::Create(7));
        assert_eq!(next_step(true, Some(7), Some(7)), Step::Keep);
        assert_eq!(next_step(true, Some(7), Some(9)), Step::Move(9));
        assert_eq!(next_step(true, Some(7), None), Step::Keep);
        assert_eq!(next_step(true, None, None), Step::Wait);
        assert_eq!(next_step(false, Some(7), Some(7)), Step::Destroy);
        assert_eq!(next_step(false, None, Some(7)), Step::Keep);
    }

    #[test]
    fn a_missing_monitor_is_waited_for_unless_none_was_ever_found() {
        let night = Duration::from_secs(8 * 3600);
        assert!(!gives_up(true, night));
        assert!(!gives_up(false, Duration::from_secs(1)));
        assert!(gives_up(false, Duration::from_secs(5)));
    }

    #[test]
    fn a_closed_surface_stays_closed_for_a_moment_but_only_on_that_output() {
        let start = Instant::now();
        let mut closes = Closes::default();
        assert_eq!(closes.reopen(7, start), Reopen::Now);
        closes.add(7, true, start);
        assert_eq!(closes.reopen(7, start), Reopen::Later);
        assert_eq!(closes.reopen(8, start), Reopen::Now, "plugged in again");
        assert_eq!(closes.reopen(7, start + COOLDOWN), Reopen::Now);
    }

    #[test]
    fn a_surface_closed_before_it_had_a_size_was_refused() {
        let start = Instant::now();
        let mut closes = Closes::default();
        closes.add(7, false, start);
        // Not before there was time for the monitor to be gone.
        assert_eq!(closes.reopen(7, start), Reopen::Later);
        let after = closes.reopen(7, start + COOLDOWN);
        assert!(matches!(after, Reopen::Never(_)), "{after:?}");
        assert_eq!(closes.reopen(8, start + COOLDOWN), Reopen::Now);
    }

    #[test]
    fn only_closes_in_quick_succession_add_up() {
        let start = Instant::now();
        let mut closes = Closes::default();
        let mut now = start;
        for _ in 1..MAX_CLOSES {
            closes.add(7, true, now);
            now += COOLDOWN;
            assert_eq!(closes.reopen(7, now), Reopen::Now);
        }
        closes.add(7, true, now);
        let after = closes.reopen(7, now + COOLDOWN);
        assert!(matches!(after, Reopen::Never(_)), "{after:?}");

        // A monitor that goes to sleep every night.
        let mut closes = Closes::default();
        for _ in 0..30 {
            now += UNRELATED;
            closes.add(7, true, now);
            assert_eq!(closes.reopen(7, now + COOLDOWN), Reopen::Now);
        }
    }

    #[test]
    fn wheels_scroll_by_detent_and_touchpads_by_pixel() {
        let wheel = Axis {
            pixels: (0.0, 15.0),
            steps: (0, 120),
        };
        assert_eq!(wheel.delta(), Some((0.0, -60.0)));
        let fine = Axis {
            pixels: (0.0, 3.75),
            steps: (0, -30),
        };
        assert_eq!(fine.delta(), Some((0.0, 15.0)));
        let pad = Axis {
            pixels: (2.0, -7.5),
            steps: (0, 0),
        };
        assert_eq!(pad.delta(), Some((-2.0, 7.5)));
        assert_eq!(Axis::default().delta(), None);
    }

    #[test]
    fn evdev_buttons_map_to_slints() {
        use slint::platform::PointerEventButton as Button;
        assert_eq!(pointer_button(0x110), Button::Left);
        assert_eq!(pointer_button(0x111), Button::Right);
        assert_eq!(pointer_button(0x112), Button::Middle);
        assert_eq!(pointer_button(0x113), Button::Back);
        assert_eq!(pointer_button(0x114), Button::Forward);
        assert_eq!(pointer_button(0x11f), Button::Other);
    }
}
