use crate::config::Config;
use crate::state::View;
use crate::AppWindow;
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Decoded RGBA pixels. `Send`, so workers build it and the UI thread only wraps it
/// in an `Image` (no copy).
pub(crate) type Pixels = SharedPixelBuffer<Rgba8Pixel>;

type Decoded = Option<Pixels>;
type Results = Arc<Mutex<VecDeque<(Uuid, bool, Decoded)>>>;

/// How long one drain tick may spend turning decoded pixels into `Image`s.
const DRAIN_BUDGET: Duration = Duration::from_millis(4);
const DRAIN_TICK: Duration = Duration::from_millis(16);
/// The splash lifts after this even if the first screenful is still decoding.
const SPLASH_MAX: Duration = Duration::from_secs(8);

struct WarmState {
    gen: u64,
    done: usize,
    total: usize,
    /// Covers of the first screenful still to arrive; the splash lifts at zero.
    first_left: usize,
    pending: VecDeque<(Uuid, bool, Decoded)>,
    cfg: Option<Rc<RefCell<Config>>>,
    view: Option<Rc<View>>,
    drain: Option<slint::Timer>,
    cancel: Option<Arc<AtomicBool>>,
}

thread_local! {
    static WARM: RefCell<WarmState> = const {
        RefCell::new(WarmState {
            gen: 0,
            done: 0,
            total: 0,
            first_left: 0,
            pending: VecDeque::new(),
            cfg: None,
            view: None,
            drain: None,
            cancel: None,
        })
    };
}

/// True while a warm run is still patching covers into the library. The marquee
/// window keeps requesting redraws while this holds, so covers that arrive after
/// the splash has lifted still paint there.
pub(crate) fn covers_streaming() -> bool {
    WARM.with(|w| w.borrow().view.is_some())
}

thread_local! {
    static ON_WARM_START: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

/// Run `f` each time a warm run starts streaming covers, so the marquee can
/// start its redraw tick then rather than at its next slow poll.
pub(crate) fn on_warm_start(f: impl Fn() + 'static) {
    ON_WARM_START.with(|h| *h.borrow_mut() = Some(Rc::new(f)));
}

fn warm_order(map: &[usize], total: usize, focused: i32) -> (Vec<usize>, usize) {
    marquee_core::library::warm_order(map, total, focused.max(0) as usize)
}

pub(crate) fn warm_covers(app: &AppWindow, view: &Rc<View>, cfg: &Rc<RefCell<Config>>) {
    let (total, first_n, jobs): (usize, usize, VecDeque<(Uuid, bool, String)>) = {
        let c = cfg.borrow();
        let total = c.library.games.len();
        let (order, first_n) = warm_order(&view.map.borrow(), total, app.get_focused_index());
        let jobs = order
            .into_iter()
            .enumerate()
            .map(|(k, i)| {
                let g = &c.library.games[i];
                (g.id, k < first_n, g.icon_path.clone())
            })
            .collect();
        (total, first_n, jobs)
    };

    let cancel = Arc::new(AtomicBool::new(false));
    let my_gen = WARM.with(|w| {
        let mut w = w.borrow_mut();
        // A superseded run's workers would keep decoding into an orphaned buffer the
        // drain timer never reads — tell them to stop.
        if let Some(prev) = w.cancel.replace(cancel.clone()) {
            prev.store(true, Ordering::Relaxed);
        }
        w.gen = w.gen.wrapping_add(1);
        w.done = 0;
        w.total = total;
        w.first_left = first_n;
        w.pending.clear();
        w.cfg = Some(cfg.clone());
        w.view = Some(view.clone());
        w.drain = None;
        w.gen
    });

    if total == 0 {
        app.set_warming(false);
        WARM.with(|w| {
            let mut w = w.borrow_mut();
            w.view = None;
            w.cfg = None;
        });
        return;
    }
    if first_n == 0 {
        // Everything is filtered out: nothing on screen to wait for.
        app.set_warming(false);
    }

    let results: Results = Arc::new(Mutex::new(VecDeque::with_capacity(total)));
    // Workers pop from the front, so covers nearest the focused tile decode first.
    let queue = Arc::new(Mutex::new(jobs));
    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(total)
        .min(8);
    for _ in 0..workers {
        let queue = queue.clone();
        let results = results.clone();
        let cancel = cancel.clone();
        std::thread::spawn(move || loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let job = queue
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pop_front();
            let Some((id, is_first, path)) = job else {
                break;
            };
            // Covers go through the disk art cache (keyed source+mtime+edge) so a
            // reboot re-reads raw RGBA instead of re-decoding every source image.
            let decoded =
                std::panic::catch_unwind(|| crate::artcache::ensure(&path, COVER_MAX_EDGE))
                    .unwrap_or(None)
                    .map(|art| Pixels::clone_from_slice(&art.rgba, art.width, art.height));
            results
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_back((id, is_first, decoded));
        });
    }

    let timer = slint::Timer::default();
    {
        let app_weak = app.as_weak();
        let results = results.clone();
        timer.start(slint::TimerMode::Repeated, DRAIN_TICK, move || {
            drain_covers(my_gen, &results, &app_weak);
        });
    }
    WARM.with(|w| w.borrow_mut().drain = Some(timer));

    let app_weak = app.as_weak();
    slint::Timer::single_shot(SPLASH_MAX, move || {
        if WARM.with(|w| w.borrow().gen == my_gen) {
            if let Some(app) = app_weak.upgrade() {
                app.set_warming(false);
            }
        }
    });

    if let Some(f) = ON_WARM_START.with(|h| h.borrow().clone()) {
        f();
    }
}

fn drain_covers(my_gen: u64, results: &Results, app_weak: &slint::Weak<AppWindow>) {
    let pair = WARM.with(|w| {
        let w = w.borrow();
        if w.gen == my_gen {
            w.view.clone().zip(w.cfg.clone())
        } else {
            None
        }
    });
    let Some((view, cfg)) = pair else { return };

    let mut ready = {
        let mut q = results
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        q.drain(..).collect::<VecDeque<_>>()
    };
    WARM.with(|w| {
        let mut w = w.borrow_mut();
        if w.gen == my_gen {
            w.pending.append(&mut ready);
        }
    });

    // Apply as many covers as fit in the budget rather than a fixed count, so fast
    // disk-cache reads aren't held back by the tick rate. Always applies at least one.
    let start = Instant::now();
    let mut n = 0;
    let mut first_hits = 0;
    loop {
        let next = WARM.with(|w| {
            let mut w = w.borrow_mut();
            (w.gen == my_gen).then(|| w.pending.pop_front()).flatten()
        });
        let Some((id, is_first, decoded)) = next else {
            break;
        };
        n += 1;
        if is_first {
            first_hits += 1;
        }
        if let Some(px) = decoded {
            let source_i = cfg.borrow().library.games.iter().position(|g| g.id == id);
            if let Some(source_i) = source_i {
                patch_cover(&view, source_i, Image::from_rgba8(px));
            }
        }
        if start.elapsed() >= DRAIN_BUDGET {
            break;
        }
    }
    if n == 0 {
        return;
    }

    let (first_done, finished) = WARM.with(|w| {
        let mut w = w.borrow_mut();
        if w.gen != my_gen {
            return (false, false);
        }
        let had_first = w.first_left > 0;
        w.first_left = w.first_left.saturating_sub(first_hits);
        w.done += n;
        (had_first && w.first_left == 0, w.done >= w.total)
    });
    if first_done || finished {
        if let Some(app) = app_weak.upgrade() {
            app.set_warming(false);
        }
    }
    if finished {
        WARM.with(|w| {
            let mut w = w.borrow_mut();
            w.view = None;
            w.cfg = None;
            w.pending.clear();
            if let Some(t) = w.drain.as_ref() {
                t.stop();
            }
        });
    }
}

fn patch_cover(view: &View, source_i: usize, cover: Image) {
    if let Some(mut g) = view.games.row_data(source_i) {
        g.cover = cover;
        g.has_cover = true;
        view.games.set_row_data(source_i, g.clone());
        if let Some(d) = view.display_of(source_i) {
            view.model.set_row_data(d as usize, g);
        }
    }
}

pub(crate) const COVER_MAX_EDGE: u32 = 512;
pub(crate) const BANNER_MAX_EDGE: u32 = 1600;

pub(crate) fn cached_to_pixels(art: crate::artcache::CachedArt) -> Pixels {
    Pixels::clone_from_slice(&art.rgba, art.width, art.height)
}

pub(crate) fn decode_rgba(path: &str, max_edge: u32) -> Option<Pixels> {
    crate::artcache::decode_rgba(path, max_edge).map(cached_to_pixels)
}

pub(crate) fn load_image(path: &str, max_edge: u32) -> (Image, bool) {
    match decode_rgba(path, max_edge) {
        Some(px) => (Image::from_rgba8(px), true),
        None => (Image::default(), false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warm_order_starts_at_focus_and_fans_out() {
        let map: Vec<usize> = (0..6).collect();
        let (order, first) = warm_order(&map, 6, 2);
        assert_eq!(order, vec![2, 3, 1, 4, 0, 5]);
        assert_eq!(first, 6);
    }

    #[test]
    fn warm_order_follows_display_then_hidden() {
        // Display shows sources 4, 1, 3 (sorted/filtered); 0 and 2 are hidden.
        let (order, first) = warm_order(&[4, 1, 3], 5, 0);
        assert_eq!(order, vec![4, 1, 3, 0, 2]);
        assert_eq!(first, 3);
    }

    #[test]
    fn warm_order_caps_first_screen_and_clamps_focus() {
        let map: Vec<usize> = (0..100).collect();
        let (order, first) = warm_order(&map, 100, 500);
        assert_eq!(order.len(), 100);
        assert_eq!(order[0], 99);
        assert_eq!(first, marquee_core::library::FIRST_SCREEN_EACH_SIDE * 2 + 1);
        let (order, first) = warm_order(&[], 3, 0);
        assert_eq!(order, vec![0, 1, 2]);
        assert_eq!(first, 0);
    }
}
