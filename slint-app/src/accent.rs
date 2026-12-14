use marquee_core::palette::readable_accent;
use slint::{Color, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

const FADE: Duration = Duration::from_millis(200);
const TICK: Duration = Duration::from_millis(33);

thread_local! {
    static BUS: Bus = Bus::new();
}

pub(crate) fn set(a: Color, b: Color) {
    BUS.with(|bus| bus.set(a, b));
}

pub(crate) fn register(apply: impl Fn(Color, Color) -> bool + 'static) {
    BUS.with(|bus| bus.register(apply));
}

fn readable(color: Color) -> Color {
    let (r, g, b) = readable_accent((color.red(), color.green(), color.blue()));
    Color::from_rgb_u8(r, g, b)
}

struct Bus {
    cur: Cell<(Color, Color)>,
    sinks: RefCell<Vec<Animator>>,
}

impl Bus {
    fn new() -> Self {
        let seed = (
            Color::from_rgb_u8(0x2e, 0xe6, 0xc8),
            Color::from_rgb_u8(0xa0, 0x89, 0xff),
        );
        Self {
            cur: Cell::new(seed),
            sinks: RefCell::new(Vec::new()),
        }
    }

    fn set(&self, a: Color, b: Color) {
        // Older art caches store the original stops and bypass extraction.
        // Correct them before starting a fade on either screen.
        let (a, b) = (readable(a), readable(b));
        if (a, b) == self.cur.get() {
            return;
        }
        self.cur.set((a, b));
        let mut sinks = self.sinks.borrow_mut();
        sinks.retain(|s| {
            if s.fade_to(a, b) {
                true
            } else {
                s.timer.stop();
                false
            }
        });
    }

    fn register(&self, apply: impl Fn(Color, Color) -> bool + 'static) {
        let (a, b) = self.cur.get();
        let anim = Animator::new(apply, (a, b));
        if anim.snap(a, b) {
            self.sinks.borrow_mut().push(anim);
        }
    }
}

struct Animator {
    timer: Rc<Timer>,
    cursor: Rc<RefCell<Cursor>>,
    apply: Rc<dyn Fn(Color, Color) -> bool>,
}

struct Cursor {
    from: (Color, Color),
    to: (Color, Color),
    start: Instant,
}

impl Animator {
    fn new(apply: impl Fn(Color, Color) -> bool + 'static, init: (Color, Color)) -> Self {
        Self {
            timer: Rc::new(Timer::default()),
            cursor: Rc::new(RefCell::new(Cursor {
                from: init,
                to: init,
                start: Instant::now(),
            })),
            apply: Rc::new(apply),
        }
    }

    fn snap(&self, a: Color, b: Color) -> bool {
        *self.cursor.borrow_mut() = Cursor {
            from: (a, b),
            to: (a, b),
            start: Instant::now(),
        };
        (self.apply)(a, b)
    }

    fn value_now(&self) -> (Color, Color) {
        let c = self.cursor.borrow();
        let t = smooth(progress(c.start));
        (lerp(c.from.0, c.to.0, t), lerp(c.from.1, c.to.1, t))
    }

    fn fade_to(&self, a: Color, b: Color) -> bool {
        let cur = self.value_now();
        *self.cursor.borrow_mut() = Cursor {
            from: cur,
            to: (a, b),
            start: Instant::now(),
        };
        if !(self.apply)(cur.0, cur.1) {
            return false;
        }

        let cursor = self.cursor.clone();
        let apply = self.apply.clone();
        let weak = Rc::downgrade(&self.timer);
        self.timer.start(TimerMode::Repeated, TICK, move || {
            let (from, to, start) = {
                let c = cursor.borrow();
                (c.from, c.to, c.start)
            };
            let t = progress(start);
            let e = smooth(t);
            let alive = apply(lerp(from.0, to.0, e), lerp(from.1, to.1, e));
            if !alive || t >= 1.0 {
                if let Some(timer) = weak.upgrade() {
                    timer.stop();
                }
            }
        });
        true
    }
}

fn progress(start: Instant) -> f32 {
    (start.elapsed().as_secs_f32() / FADE.as_secs_f32()).clamp(0.0, 1.0)
}

fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: Color, b: Color, t: f32) -> Color {
    let m = |x: u8, y: u8| {
        (x as f32 + (y as f32 - x as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Color::from_argb_u8(
        m(a.alpha(), b.alpha()),
        m(a.red(), b.red()),
        m(a.green(), b.green()),
        m(a.blue(), b.blue()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::ComponentHandle;

    fn assert_readable(a: Color, b: Color) {
        let linear = |v: u8| {
            let v = v as f32 / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let luminance = |c: Color| {
            0.2126 * linear(c.red()) + 0.7152 * linear(c.green()) + 0.0722 * linear(c.blue())
        };
        let (x, y) = (luminance(a), luminance(b));
        let ratio = (x.max(y) + 0.05) / (x.min(y) + 0.05);
        assert!(ratio >= 4.5, "{a:?} and {b:?} have contrast {ratio}");
    }

    #[test]
    fn theme_labels_and_gradient_text_keep_contrast() {
        i_slint_backend_testing::init_no_event_loop();
        let app = crate::AppWindow::new().unwrap();
        let theme = app.global::<crate::Theme>();
        for dark in [false, true] {
            theme.set_dark(dark);
            let panel = if dark {
                theme.get_surface2()
            } else {
                theme.get_bg_tint()
            };
            for label in [
                theme.get_text3(),
                theme.get_warning(),
                theme.get_ok(),
                theme.get_bad(),
                theme.get_error_text(),
                theme.get_favorite(),
            ] {
                assert_readable(label, panel);
            }
            let stops = [
                theme.get_accent_a_base(),
                theme.get_accent_b_base(),
                readable(Color::from_rgb_u8(0, 0, 255)),
                readable(Color::from_rgb_u8(255, 0, 0)),
                readable(Color::from_rgb_u8(0, 255, 0)),
                readable(Color::from_rgb_u8(0, 0, 0)),
                Color::from_rgb_u8(255, 255, 255),
            ];
            // Check both gradient stops and intermediate colors in art fades.
            for a in stops {
                for b in stops {
                    for step in 0..=16 {
                        let color = lerp(a, b, step as f32 / 16.0);
                        assert_readable(color, theme.get_text_on_accent());
                        theme.set_accent_a(color);
                        assert_readable(theme.get_accent_ink(), panel);
                    }
                }
            }
        }
    }

    #[test]
    fn cached_stops_are_corrected_before_broadcast() {
        let bus = Bus::new();
        let blue = Color::from_rgb_u8(0, 0, 255);
        let red = Color::from_rgb_u8(255, 0, 0);
        bus.set(blue, red);
        let (a, b) = bus.cur.get();
        assert_eq!((a, b), (readable(blue), readable(red)));
        assert!(a.red() > 0 && b.green() > 0);
        bus.set(a, b);
        assert_eq!(bus.cur.get(), (a, b));
    }

    #[test]
    fn smooth_and_lerp_respect_endpoints_and_bounds() {
        assert_eq!(smooth(0.0), 0.0);
        assert_eq!(smooth(0.5), 0.5);
        assert_eq!(smooth(1.0), 1.0);

        let a = Color::from_argb_u8(255, 0, 100, 200);
        let b = Color::from_argb_u8(255, 200, 100, 0);
        assert_eq!(lerp(a, b, 0.0), a);
        assert_eq!(lerp(a, b, 1.0), b);
        assert_eq!(lerp(a, b, -2.0), Color::from_argb_u8(255, 0, 100, 255));
        assert_eq!(lerp(a, b, 5.0), Color::from_argb_u8(255, 255, 100, 0));
        let mid = lerp(a, b, 0.5);
        assert_eq!((mid.red(), mid.green(), mid.blue()), (100, 100, 100));
    }
}
