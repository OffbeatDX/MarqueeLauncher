use crate::config::Config;
use crate::state::{State, View};
use crate::ui_model::{banner_path, focused_game_index, Pixels, BANNER_MAX_EDGE, COVER_MAX_EDGE};
use crate::{artcache, AppWindow, Theme};
use slint::{Color, ComponentHandle, Image};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

// Decodes are full-window now (the banner is the backdrop), so fewer fit.
const CACHE_CAP: usize = if cfg!(target_pointer_width = "32") {
    4
} else {
    8
};

/// How long focus has to rest before the worker starts reading a banner. Longer than
/// the fastest held-direction repeat (80 ms on a pad, 50 ms on a key), so the games
/// passed over are never decoded.
const SETTLE: Duration = Duration::from_millis(110);

struct HeroState {
    /// Bumped on every focus change: only the latest request may paint.
    gen: u64,
    /// Bumped when cached art goes stale (`invalidate_and_refresh`): results decoded
    /// before that must not land in the cache.
    epoch: u64,
    /// Most recently used last.
    cache: Vec<(String, Image, bool)>,
}

thread_local! {
    static HERO: RefCell<HeroState> = const {
        RefCell::new(HeroState { gen: 0, epoch: 0, cache: Vec::new() })
    };
    static WORKER: RefCell<Option<Arc<Worker>>> = const { RefCell::new(None) };
    static LAST_TARGET: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static ACCENTS: RefCell<HashMap<String, Option<(Color, Color)>>> = RefCell::new(HashMap::new());
    static REVEAL: RefCell<Reveal> = RefCell::new(Reveal::default());
}

/// Added to the dissolve's length before the next reveal may start, so a slot
/// has always finished fading and reset before it is given new art.
const REVEAL_MARGIN: Duration = Duration::from_millis(80);

/// `Reveal::shown` after cached art went stale: matches no source (not even
/// "no art"), so the next request always starts a reveal.
const STALE: &str = "\0";

/// The backdrop's reveals, one at a time. A request replaces whatever is
/// waiting; it starts once focus has rested and the reveal on screen is over,
/// so each one plays in full and games passed over never start one.
#[derive(Default)]
struct Reveal {
    /// The banner on screen or dissolving in ("" for none).
    shown: String,
    /// The focused display index when it started: the next one arrives from
    /// the side the focus moved to.
    shown_index: i32,
    /// The latest request not yet started; the inner `None` is "no art".
    pending: Option<Option<(String, Image)>>,
    busy_until: Option<Instant>,
    timer: slint::Timer,
}

impl Reveal {
    /// Queue `want` unless it is already where the backdrop is heading.
    /// Returns how long to wait before starting it (at least `wait`).
    fn request(
        &mut self,
        want: Option<(String, Image)>,
        wait: Duration,
        now: Instant,
    ) -> Option<Duration> {
        let src = want.as_ref().map_or("", |(s, _)| s.as_str());
        let heading = match &self.pending {
            Some(p) => p.as_ref().map_or("", |(s, _)| s.as_str()),
            None => self.shown.as_str(),
        };
        if heading == src {
            return None;
        }
        self.pending = Some(want);
        let busy = self
            .busy_until
            .map(|t| t.saturating_duration_since(now))
            .unwrap_or_default();
        Some(wait.max(busy))
    }

    /// Take the waiting request, unless there is none or it is what's shown
    /// (focus came back before it started).
    fn take(&mut self) -> Option<Option<(String, Image)>> {
        let want = self.pending.take()?;
        let src = want.as_ref().map_or("", |(s, _)| s.as_str());
        (self.shown != src).then_some(want)
    }
}

/// The side new art arrives from: the way focus moved since the art it
/// replaces, or straight on when there was none.
fn reveal_dir(had_art: bool, from: i32, to: i32) -> f32 {
    if had_art {
        (to - from).signum() as f32
    } else {
        0.0
    }
}

/// One banner to read. `show` carries the focus generation for the focused game;
/// `None` is a neighbour prefetch that only fills the in-memory cache.
struct Job {
    show: Option<u64>,
    epoch: u64,
    source: String,
    key: String,
    target: u32,
}

struct Done {
    show: Option<u64>,
    epoch: u64,
    source: String,
    key: String,
    decoded: Option<Pixels>,
    accents: Option<(Color, Color)>,
}

struct Slot {
    jobs: VecDeque<Job>,
    posted: Instant,
}

/// The single long-lived banner reader. The UI thread replaces the whole job list
/// on every focus change (latest wins); the worker waits for `SETTLE` after the
/// last post before taking the first job.
struct Worker {
    slot: Mutex<Slot>,
    cv: Condvar,
}

impl Worker {
    fn spawn(app_weak: slint::Weak<AppWindow>) -> Arc<Self> {
        let w = Arc::new(Worker {
            slot: Mutex::new(Slot {
                jobs: VecDeque::new(),
                posted: Instant::now(),
            }),
            cv: Condvar::new(),
        });
        let worker = w.clone();
        let spawned = std::thread::Builder::new()
            .name("hero-banner".into())
            .spawn(move || worker.run(app_weak));
        if let Err(e) = spawned {
            log::warn!("hero: couldn't start the banner worker: {e}");
        }
        w
    }

    fn post(&self, jobs: Vec<Job>) {
        let mut s = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.jobs = jobs.into();
        s.posted = Instant::now();
        self.cv.notify_one();
    }

    fn next(&self) -> Job {
        let mut s = self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if s.jobs.is_empty() {
                s = self
                    .cv
                    .wait(s)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }
            let rested = s.posted.elapsed();
            if rested < SETTLE {
                s = self
                    .cv
                    .wait_timeout(s, SETTLE - rested)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
                continue;
            }
            if let Some(job) = s.jobs.pop_front() {
                return job;
            }
        }
    }

    fn run(&self, app_weak: slint::Weak<AppWindow>) {
        loop {
            let job = self.next();
            let Job {
                show,
                epoch,
                source,
                key,
                target,
            } = job;
            // Don't let a decode panic kill the worker — catch it and still post a
            // result so the banner doesn't stay blank.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let Some((decoded, accents)) = crate::ui_model::cached_pixels(&source, target)
                else {
                    return (None, None);
                };
                let accents = accents.map(|(x, y)| {
                    (
                        Color::from_rgb_u8(x.0, x.1, x.2),
                        Color::from_rgb_u8(y.0, y.1, y.2),
                    )
                });
                (Some(decoded), accents)
            }));
            let (decoded, accents) = result.unwrap_or_else(|_| {
                log::warn!("hero: banner decode panicked for {source}");
                (None, None)
            });
            let done = Done {
                show,
                epoch,
                source,
                key,
                decoded,
                accents,
            };
            let aw = app_weak.clone();
            if slint::invoke_from_event_loop(move || finish(done, aw)).is_err() {
                return; // event loop is gone
            }
        }
    }
}

fn post_jobs(jobs: Vec<Job>) {
    WORKER.with(|w| {
        if let Some(w) = w.borrow().as_ref() {
            w.post(jobs);
        }
    });
}

/// The full-window art behind the library. It is the hero banner itself (the
/// same `Image`, so no second copy of the pixels), dissolved between the two
/// slots in `app.slint`. `wait` is how long focus must rest first: `SETTLE`
/// for art that was ready at once, nothing for art the worker already waited on.
fn set_backdrop(app: &AppWindow, source: &str, img: Option<Image>, wait: Duration) {
    let want = img.map(|img| (source.to_string(), img));
    let delay = REVEAL.with(|r| r.borrow_mut().request(want, wait, Instant::now()));
    match delay {
        None => {}
        Some(d) if d.is_zero() => {
            REVEAL.with(|r| r.borrow().timer.stop());
            start_reveal(app);
        }
        Some(d) => {
            let aw = app.as_weak();
            REVEAL.with(|r| {
                r.borrow()
                    .timer
                    .start(slint::TimerMode::SingleShot, d, move || {
                        if let Some(app) = aw.upgrade() {
                            start_reveal(&app);
                        }
                    })
            });
        }
    }
}

fn start_reveal(app: &AppWindow) {
    let Some(want) = REVEAL.with(|r| r.borrow_mut().take()) else {
        return;
    };
    let cur = app.get_focused_index();
    let from = REVEAL.with(|r| r.borrow().shown_index);
    let shown = match want {
        Some((source, img)) => {
            let had = app.get_backdrop_has();
            let dir = reveal_dir(had, from, cur);
            // From no art the upper slot takes it: the lower one only ever
            // cuts in beneath the upper (BackdropSlot.top).
            if had && app.get_backdrop_flip() {
                app.set_backdrop_dir_a(dir);
                app.set_backdrop_a(img);
                app.set_backdrop_flip(false);
            } else {
                app.set_backdrop_dir_b(dir);
                app.set_backdrop_b(img);
                app.set_backdrop_flip(true);
            }
            app.set_backdrop_has(true);
            source
        }
        None => {
            app.set_backdrop_has(false);
            String::new()
        }
    };
    let fade = Duration::from_millis(app.global::<Theme>().get_dur_art().max(0) as u64);
    REVEAL.with(|r| {
        let mut r = r.borrow_mut();
        r.shown = shown;
        r.shown_index = cur;
        r.busy_until = Some(Instant::now() + fade + REVEAL_MARGIN);
    });
}

fn set_accent(a: Color, b: Color) {
    crate::accent::set(a, b);
}

fn reset_accent(app: &AppWindow) {
    let t = app.global::<Theme>();
    set_accent(t.get_accent_a_base(), t.get_accent_b_base());
}

/// Show the accent extracted from `source`'s banner, or the theme's own until it
/// has been read.
fn apply_accent(app: &AppWindow, source: &str) {
    match ACCENTS.with(|m| m.borrow().get(source).copied()).flatten() {
        Some((a, b)) => set_accent(a, b),
        None => reset_accent(app),
    }
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    {
        let aw = app.as_weak();
        crate::accent::register(move |a, b| {
            let Some(app) = aw.upgrade() else {
                return false;
            };
            let t = app.global::<Theme>();
            t.set_accent_a(a);
            t.set_accent_b(b);
            true
        });
    }
    WORKER.with(|w| *w.borrow_mut() = Some(Worker::spawn(app.as_weak())));

    let app_weak = app.as_weak();
    let view = st.view.clone();
    let cfg = st.cfg.clone();
    app.on_focus_changed(move || {
        if let Some(app) = app_weak.upgrade() {
            crate::ui_model::refresh_covers();
            load_focused(&app, &view, &cfg);
        }
    });
}

/// Banners either side of focus that the boot prewarm decodes into the disk
/// cache when missing. The rest of the library is decoded on demand as focus
/// reaches it: a cold cache doesn't spend minutes of disk and CPU on art that
/// may never be shown.
const PREWARM_BANNERS: usize = 24;

pub(crate) fn prewarm(app: &AppWindow, st: &State) {
    let focused = app.get_focused_index().max(0) as usize;
    let groups = prewarm_groups(
        &st.cfg.borrow(),
        &st.view.map.borrow(),
        focused,
        target_edge(app),
    );
    artcache::prewarm(groups);
}

/// What the boot prewarm decodes and what its sweep keeps. Every group names
/// the whole library, so the sweep keeps entries for games not decoded now.
fn prewarm_groups(
    cfg: &Config,
    map: &[usize],
    focused: usize,
    target: u32,
) -> Vec<artcache::ArtGroup> {
    let games = &cfg.library.games;
    let (order, _) = marquee_core::library::warm_order(map, games.len(), focused);
    let banners: Vec<String> = order
        .iter()
        .filter_map(|&i| games.get(i))
        .map(|g| banner_path(g).to_string())
        .collect();
    let covers: Vec<String> = order
        .iter()
        .filter_map(|&i| games.get(i))
        .map(|g| g.icon_path.clone())
        .collect();
    vec![
        artcache::ArtGroup {
            sources: banners.clone(),
            target,
            decode_limit: PREWARM_BANNERS,
            pinned: false,
        },
        // The second screen's now-playing banner reads its own 1600px entries.
        artcache::ArtGroup {
            sources: banners,
            target: BANNER_MAX_EDGE,
            decode_limit: 0,
            pinned: false,
        },
        // Keep disk entries even for covers outside the resident window.
        artcache::ArtGroup {
            sources: covers,
            target: COVER_MAX_EDGE,
            decode_limit: 0,
            pinned: true,
        },
    ]
}

pub(crate) fn invalidate_and_refresh(app: &AppWindow) {
    HERO.with(|h| {
        let mut h = h.borrow_mut();
        h.cache.clear();
        h.gen = h.gen.wrapping_add(1);
        h.epoch = h.epoch.wrapping_add(1);
    });
    ACCENTS.with(|m| m.borrow_mut().clear());
    REVEAL.with(|r| r.borrow_mut().shown = STALE.to_string());
    app.invoke_focus_changed();
}

pub(super) fn cached_banner(app: &AppWindow, source: &str) -> Option<Image> {
    lru_get(&format!("{source}|{}", target_edge(app))).and_then(|(img, has)| has.then_some(img))
}

fn target_edge(app: &AppWindow) -> u32 {
    let sz = app.window().size();
    let long = sz.width.max(sz.height);
    if long == 0 {
        return BANNER_MAX_EDGE;
    }
    // The banner fills the window as the backdrop. 0.8 of the long edge keeps it
    // sharp enough under the scrims without the decode (and its disk cache entry)
    // growing to full size. Quantized to 256px buckets so a drag-resize doesn't
    // mint a fresh decode per pixel and the disk cache doesn't fill with
    // near-duplicate entries.
    ((long as f32 * 0.8).round() as u32)
        .div_ceil(256)
        .saturating_mul(256)
        .clamp(768, 2048)
}

/// Called every frame from the rendering notifier: when a resize crosses a decode
/// bucket (e.g. windowed -> fullscreen), reload the hero art at the new target —
/// otherwise the old smaller decode stays on screen, upscaled, until the next
/// focus change.
pub(crate) fn viewport_check(app: &AppWindow) {
    let target = target_edge(app);
    if LAST_TARGET.with(|c| c.replace(target)) != target {
        app.invoke_focus_changed();
    }
}

/// Prefetch jobs for the tiles either side of the focused one whose banners aren't
/// in the in-memory cache yet, so a single step shows its art at once.
fn neighbour_jobs(app: &AppWindow, view: &View, cfg: &Config, target: u32, epoch: u64) -> Vec<Job> {
    let d = app.get_focused_index();
    [d + 1, d - 1]
        .into_iter()
        .filter_map(|nd| view.source_index(nd))
        .filter_map(|i| cfg.library.games.get(i))
        .map(|g| banner_path(g).to_string())
        .filter(|s| !s.trim().is_empty())
        .filter_map(|source| {
            let key = format!("{source}|{target}");
            (!lru_has(&key)).then_some(Job {
                show: None,
                epoch,
                source,
                key,
                target,
            })
        })
        .collect()
}

fn load_focused(app: &AppWindow, view: &Rc<View>, cfg: &Rc<RefCell<Config>>) {
    // Every focus change supersedes a decode still in flight — including the
    // early returns below, where the new game's art is cached or absent.
    // Bumping only on the decode path let a slow decode for the previous game
    // land after a cache hit and paint its banner and accent over this one.
    let (my_gen, epoch) = HERO.with(|h| {
        let mut h = h.borrow_mut();
        h.gen = h.gen.wrapping_add(1);
        (h.gen, h.epoch)
    });
    let source = focused_game_index(app, view).and_then(|idx| {
        cfg.borrow()
            .library
            .games
            .get(idx)
            .map(|g| banner_path(g).to_string())
    });
    let Some(source) = source else {
        post_jobs(Vec::new());
        app.set_hero_has_banner(false);
        reset_accent(app);
        set_backdrop(app, "", None, SETTLE);
        return;
    };
    let target = target_edge(app);
    let key = format!("{source}|{target}");
    let neighbours = neighbour_jobs(app, view, &cfg.borrow(), target, epoch);

    if let Some((img, has)) = lru_get(&key) {
        // Already decoded: show it now, with no settle delay.
        post_jobs(neighbours);
        app.set_hero_banner(img);
        app.set_hero_has_banner(has);
        apply_accent(app, &source);
        set_backdrop(app, &key, has.then(|| app.get_hero_banner()), SETTLE);
        return;
    }

    apply_accent(app, &source);
    // Only the worker stats the source and probes the disk cache.
    app.set_hero_has_banner(false);
    // The backdrop keeps the art it has until this game's is read (or turns
    // out to be missing); a reveal still waiting for another game is dropped.
    REVEAL.with(|r| {
        let mut r = r.borrow_mut();
        r.pending = None;
        r.timer.stop();
    });
    let mut jobs = Vec::with_capacity(1 + neighbours.len());
    jobs.push(Job {
        show: Some(my_gen),
        epoch,
        source,
        key,
        target,
    });
    jobs.extend(neighbours);
    post_jobs(jobs);
}

fn finish(done: Done, app_weak: slint::Weak<AppWindow>) {
    let Done {
        show,
        epoch,
        source,
        key,
        decoded,
        accents,
    } = done;
    let (cur_gen, cur_epoch) = HERO.with(|h| {
        let h = h.borrow();
        (h.gen, h.epoch)
    });
    if epoch != cur_epoch {
        return; // decoded before the art changed
    }
    if decoded.is_some() {
        ACCENTS.with(|m| m.borrow_mut().insert(source.clone(), accents));
    }
    let img = decoded.map(Image::from_rgba8);
    // Superseded focus results still fill the cache: going back is then instant.
    lru_put(key.clone(), img.clone().unwrap_or_default(), img.is_some());
    if show != Some(cur_gen) {
        return;
    }
    let Some(app) = app_weak.upgrade() else {
        return;
    };
    apply_accent(&app, &source);
    match img {
        Some(img) => {
            set_backdrop(&app, &key, Some(img.clone()), Duration::ZERO);
            app.set_hero_banner(img);
            app.set_hero_has_banner(true);
        }
        None => {
            set_backdrop(&app, "", None, Duration::ZERO);
            app.set_hero_banner(Image::default());
            app.set_hero_has_banner(false);
        }
    }
}

/// Look up a decoded banner, marking it most recently used.
fn lru_get(key: &str) -> Option<(Image, bool)> {
    HERO.with(|h| {
        let mut h = h.borrow_mut();
        let pos = h.cache.iter().position(|(k, _, _)| k == key)?;
        let entry = h.cache.remove(pos);
        let out = (entry.1.clone(), entry.2);
        h.cache.push(entry);
        Some(out)
    })
}

fn lru_has(key: &str) -> bool {
    HERO.with(|h| h.borrow().cache.iter().any(|(k, _, _)| k == key))
}

fn lru_put(key: String, img: Image, has: bool) {
    HERO.with(|h| {
        let mut h = h.borrow_mut();
        h.cache.retain(|(k, _, _)| *k != key);
        h.cache.push((key, img, has));
        while h.cache.len() > CACHE_CAP {
            h.cache.remove(0);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(source: &str) -> Job {
        Job {
            show: Some(0),
            epoch: 0,
            source: source.into(),
            key: source.into(),
            target: 0,
        }
    }

    fn art(source: &str) -> Option<(String, Image)> {
        Some((source.to_string(), Image::default()))
    }

    #[test]
    fn reveal_waits_for_the_one_on_screen() {
        let mut r = Reveal::default();
        let now = Instant::now();
        // Nothing on screen: only the caller's own wait applies.
        assert_eq!(
            r.request(art("a"), Duration::ZERO, now),
            Some(Duration::ZERO)
        );
        assert!(r.take().is_some());
        r.shown = "a".into();
        r.busy_until = Some(now + Duration::from_millis(500));
        assert_eq!(
            r.request(art("b"), SETTLE, now),
            Some(Duration::from_millis(500))
        );
        // Over: back to the caller's wait.
        let later = now + Duration::from_secs(1);
        assert_eq!(r.request(art("c"), SETTLE, later), Some(SETTLE));
    }

    #[test]
    fn reveal_skips_what_is_already_heading_on_screen() {
        let mut r = Reveal::default();
        let now = Instant::now();
        r.shown = "a".into();
        assert_eq!(r.request(art("a"), SETTLE, now), None);
        assert!(r.request(art("b"), SETTLE, now).is_some());
        assert_eq!(r.request(art("b"), SETTLE, now), None);
        // Focus came back to the shown game before "b" started: nothing plays.
        assert!(r.request(art("a"), SETTLE, now).is_some());
        assert!(r.take().is_none());
        assert!(r.pending.is_none());
    }

    #[test]
    fn stale_art_always_reveals_again() {
        let mut r = Reveal::default();
        let now = Instant::now();
        r.shown = STALE.into();
        assert!(r.request(art("a"), SETTLE, now).is_some());
        assert!(r.take().is_some());
        r.shown = STALE.into();
        assert!(r.request(None, SETTLE, now).is_some());
        assert!(r.take().is_some());
    }

    #[test]
    fn art_arrives_from_the_side_focus_moved_to() {
        assert_eq!(reveal_dir(true, 2, 5), 1.0);
        assert_eq!(reveal_dir(true, 5, 2), -1.0);
        assert_eq!(reveal_dir(true, 3, 3), 0.0);
        assert_eq!(reveal_dir(false, 2, 5), 0.0);
    }

    fn idle_worker() -> Arc<Worker> {
        Arc::new(Worker {
            slot: Mutex::new(Slot {
                jobs: VecDeque::new(),
                posted: Instant::now(),
            }),
            cv: Condvar::new(),
        })
    }

    #[test]
    fn worker_waits_for_focus_to_settle() {
        let w = idle_worker();
        let t0 = Instant::now();
        w.post(vec![job("a")]);
        assert_eq!(w.next().source, "a");
        assert!(t0.elapsed() >= SETTLE);
    }

    #[test]
    fn latest_post_replaces_pending_jobs() {
        let w = idle_worker();
        w.post(vec![job("a"), job("a-next")]);
        w.post(vec![job("b"), job("b-next")]);
        assert_eq!(w.next().source, "b");
        // Jobs queued behind the first don't wait for another settle.
        let t0 = Instant::now();
        assert_eq!(w.next().source, "b-next");
        assert!(t0.elapsed() < SETTLE);
    }

    #[test]
    fn prewarm_decodes_banners_near_focus_and_keeps_the_rest() {
        let mut cfg = Config::default();
        cfg.library.games = (0..40)
            .map(|i| crate::config::GameEntry {
                icon_path: format!("cover{i}.png"),
                banner: (i % 2 == 0).then(|| format!("banner{i}.png")),
                ..crate::config::GameEntry::default()
            })
            .collect();
        let map: Vec<usize> = (0..40).collect();
        let groups = prewarm_groups(&cfg, &map, 30, 1024);
        assert_eq!(groups.len(), 3);

        let near = &groups[0];
        assert_eq!(near.target, 1024);
        assert_eq!(near.decode_limit, PREWARM_BANNERS);
        assert!(near.decode_limit < cfg.library.games.len());
        // Focus first, then fanning out; a game without a banner falls back to
        // its cover, as the hero does.
        assert_eq!(
            near.sources[..3],
            ["banner30.png", "cover31.png", "cover29.png"]
        );
        assert_eq!(near.sources.len(), 40);

        // The second screen's 1600px entries survive the sweep without a
        // full-library decode.
        let second = &groups[1];
        assert_eq!(second.target, BANNER_MAX_EDGE);
        assert_eq!(second.decode_limit, 0);
        assert_eq!(second.sources, near.sources);

        let covers = &groups[2];
        assert_eq!(covers.target, COVER_MAX_EDGE);
        assert_eq!(covers.decode_limit, 0);
        assert!(covers.pinned && !near.pinned && !second.pinned);
        assert_eq!(covers.sources.len(), 40);
        assert_eq!(covers.sources[0], "cover30.png");
    }
}
