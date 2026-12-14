use crate::artcache::{AccentPair, GRID_EDGES};
pub(crate) use crate::artcache::{BANNER_MAX_EDGE, COVER_MAX_EDGE};
use crate::config::{Config, GameEntry};
use crate::state::View;
use crate::AppWindow;
use slint::{ComponentHandle, Image, Model, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub(crate) type Pixels = SharedPixelBuffer<Rgba8Pixel>;

pub(crate) fn cached_pixels(path: &str, edge: u32) -> Option<(Pixels, Option<AccentPair>)> {
    crate::artcache::ensure_into(path, edge, |w, h, reader| {
        let mut pixels = Pixels::new(w, h);
        reader.read_exact(pixels.make_mut_bytes()).ok()?;
        Some(pixels)
    })
}

const SMALL: bool = cfg!(target_pointer_width = "32");
const MAIN_LIMIT: usize = if SMALL { 31 } else { 63 };
const FIRST: usize = marquee_core::library::FIRST_SCREEN_EACH_SIDE * 2 + 1;
const GRID_LIMIT: usize = if SMALL { 512 } else { 1024 };
const RESULTS: usize = if SMALL { 4 } else { 8 };
const WORKERS: usize = if SMALL { 2 } else { 4 };
const DRAIN_BUDGET: Duration = Duration::from_millis(4);
const DRAIN_TICK: Duration = Duration::from_millis(16);
const SPLASH_MAX: Duration = Duration::from_secs(8);

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
struct Job {
    epoch: u64,
    id: Uuid,
    path: String,
    edge: u32,
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Job>,
    active: HashSet<Job>,
    ready: VecDeque<(Job, Option<Pixels>)>,
}

impl Queue {
    fn replace(&mut self, jobs: VecDeque<Job>, pending: &HashSet<Job>) {
        self.ready.retain(|(j, _)| pending.contains(j));
        self.jobs = jobs;
        self.jobs
            .retain(|j| !self.active.contains(j) && !self.ready.iter().any(|(r, _)| r == j));
    }

    fn take(&mut self) -> Option<Job> {
        // Reserve a result slot before decoding so even simultaneous completions fit.
        if self.ready.len() + self.active.len() >= RESULTS {
            return None;
        }
        let job = self.jobs.pop_front()?;
        self.active.insert(job.clone());
        Some(job)
    }
}

#[derive(Default)]
struct Pool {
    queue: Mutex<Queue>,
    wake: Condvar,
}

impl Pool {
    fn start() -> Arc<Self> {
        let pool = Arc::new(Self::default());
        let n = std::thread::available_parallelism()
            .map_or(2, |n| n.get())
            .min(WORKERS);
        for _ in 0..n {
            let worker = pool.clone();
            std::thread::spawn(move || worker.run());
        }
        pool
    }

    fn run(&self) {
        loop {
            let job = {
                let mut q = self.queue.lock().unwrap();
                loop {
                    if let Some(job) = q.take() {
                        break job;
                    }
                    q = self.wake.wait(q).unwrap();
                }
            };
            let pixels = std::panic::catch_unwind(|| cached_pixels(&job.path, job.edge))
                .ok()
                .flatten()
                .map(|(px, _)| px);
            let mut q = self.queue.lock().unwrap();
            q.active.remove(&job);
            q.ready.push_back((job, pixels));
        }
    }
}

struct Resident {
    hint: usize,
    job: Job,
    failed: bool,
}

struct WarmState {
    app: slint::Weak<AppWindow>,
    view: std::rc::Weak<View>,
    cfg: std::rc::Weak<RefCell<Config>>,
    epoch: u64,
    grid: (usize, usize),
    // Source hints are validated against UUID after a move or deletion.
    resident: HashMap<Uuid, Resident>,
    pending: HashSet<Job>,
    first: HashSet<Uuid>,
    drain: slint::Timer,
    refresh: slint::Timer,
}

thread_local! {
    static WARM: RefCell<Option<WarmState>> = const { RefCell::new(None) };
    static POOL: std::cell::OnceCell<Arc<Pool>> = const { std::cell::OnceCell::new() };
    static ON_WARM_START: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

pub(crate) fn covers_streaming() -> bool {
    WARM.with(|w| w.borrow().as_ref().is_some_and(|s| !s.pending.is_empty()))
}

pub(crate) fn on_warm_start(f: impl Fn() + 'static) {
    ON_WARM_START.with(|h| *h.borrow_mut() = Some(Rc::new(f)));
}

/// The carousel gets full-size covers. The grid uses smaller thumbnails,
/// capping its own RGBA at 32 MiB on x86 or 64 MiB on larger targets.
/// Walk only the visible neighbourhood, even with a huge filtered library.
fn window(map: &[usize], focused: usize, grid: (usize, usize)) -> Vec<(usize, u32)> {
    if map.is_empty() {
        return Vec::new();
    }
    let focus = focused.min(map.len() - 1);
    let mut main = vec![map[focus]];
    for distance in 1..MAIN_LIMIT.min(map.len()) {
        if let Some(&s) = map.get(focus + distance) {
            main.push(s);
        }
        if let Some(i) = focus.checked_sub(distance) {
            main.push(map[i]);
        }
        if main.len() >= MAIN_LIMIT {
            main.truncate(MAIN_LIMIT);
            break;
        }
    }
    let first = FIRST.min(main.len());
    let mut out: Vec<_> = main[..first].iter().map(|&s| (s, COVER_MAX_EDGE)).collect();
    let end = grid.1.min(map.len());
    let start = grid.0.min(end);
    let edge = if end - start > GRID_LIMIT / 4 {
        GRID_EDGES[0]
    } else {
        GRID_EDGES[1]
    };
    let start = start + (end - start).saturating_sub(GRID_LIMIT) / 2;
    for &s in map[start..end].iter().take(GRID_LIMIT) {
        if !main.contains(&s) {
            out.push((s, edge));
        }
    }
    out.extend(main[first..].iter().map(|&s| (s, COVER_MAX_EDGE)));
    out
}

pub(crate) fn warm_covers(app: &AppWindow, view: &Rc<View>, cfg: &Rc<RefCell<Config>>) {
    WARM.with(|slot| {
        let mut slot = slot.borrow_mut();
        let epoch = slot.as_ref().map_or(1, |s| s.epoch.wrapping_add(1));
        let grid = slot.as_ref().map_or((0, 0), |s| s.grid);
        *slot = Some(WarmState {
            app: app.as_weak(),
            view: Rc::downgrade(view),
            cfg: Rc::downgrade(cfg),
            epoch,
            grid,
            resident: HashMap::new(),
            pending: HashSet::new(),
            first: HashSet::new(),
            drain: slint::Timer::default(),
            refresh: slint::Timer::default(),
        });
    });
    if app.get_warming() {
        let weak = app.as_weak();
        slint::Timer::single_shot(SPLASH_MAX, move || {
            if let Some(app) = weak.upgrade() {
                app.set_warming(false);
            }
        });
    }
    refresh_covers();
}

/// Rebuilds can run with the config borrowed, before the final focus is set.
/// Coalesce all viewport and row changes until the next event-loop turn.
pub(crate) fn refresh_covers() {
    WARM.with(|slot| {
        if let Some(s) = slot.borrow().as_ref() {
            if !s.refresh.running() {
                s.refresh
                    .start(slint::TimerMode::SingleShot, Duration::ZERO, replan);
            }
        }
    });
}

/// An editor save can replace the bytes at the same path. Reject late
/// results from before that edit without invalidating the entire carousel.
pub(crate) fn invalidate_cover(id: Uuid) {
    WARM.with(|slot| {
        if let Some(s) = slot.borrow_mut().as_mut() {
            if let Some(old) = s.resident.remove(&id) {
                s.pending.remove(&old.job);
                s.first.remove(&id);
            }
            s.epoch = s.epoch.wrapping_add(1);
        }
    });
    refresh_covers();
}

pub(crate) fn set_marquee_cover_range(first: i32, end: i32) {
    WARM.with(|slot| {
        if let Some(s) = slot.borrow_mut().as_mut() {
            s.grid = (first.max(0) as usize, end.max(0) as usize);
        }
    });
    refresh_covers();
}

fn replan() {
    let streaming = WARM.with(|slot| {
        let mut slot = slot.borrow_mut();
        let s = slot.as_mut()?;
        let (app, view, cfg) = (s.app.upgrade()?, s.view.upgrade()?, s.cfg.upgrade()?);
        let c = cfg.borrow();
        let games = &c.library.games;
        let order = window(
            &view.map.borrow(),
            app.get_focused_index().max(0) as usize,
            s.grid,
        );
        let mut old = std::mem::take(&mut s.resident);
        let mut jobs = VecDeque::new();
        s.first.clear();
        let in_progress = std::mem::take(&mut s.pending);
        for (rank, (i, edge)) in order.into_iter().enumerate() {
            let Some(g) = games.get(i).filter(|g| !g.icon_path.trim().is_empty()) else {
                continue;
            };
            let previous = old.remove(&g.id).filter(|r| r.job.path == g.icon_path);
            let job = Job {
                epoch: previous.as_ref().map_or(s.epoch, |r| r.job.epoch),
                id: g.id,
                path: g.icon_path.clone(),
                edge,
            };
            // Keep a smaller thumbnail visible while upgrading to the carousel
            // size. Release larger images on downgrade to respect the RAM cap.
            let upgrading = previous.as_ref().is_some_and(|r| r.job.edge < edge);
            let prev = previous.filter(|r| r.job == job);
            // Retry unreadable art only once it leaves and re-enters the window.
            let failed = prev.as_ref().is_some_and(|r| r.failed);
            s.resident.insert(
                g.id,
                Resident {
                    hint: i,
                    job: job.clone(),
                    failed,
                },
            );
            if failed
                || (prev.is_some()
                    && !in_progress.contains(&job)
                    && view.games.row_data(i).is_some_and(|row| row.has_cover))
            {
                continue;
            }
            if prev.is_none() && !upgrading {
                patch_cover(&view, i, None);
            }
            if rank < FIRST {
                s.first.insert(g.id);
            }
            s.pending.insert(job.clone());
            jobs.push_back(job);
        }
        for (id, old) in old {
            if let Some(i) = source_of(games, id, old.hint) {
                patch_cover(&view, i, None);
            }
        }
        if s.first.is_empty() {
            app.set_warming(false);
        }
        POOL.with(|slot| {
            let pool = if jobs.is_empty() {
                let Some(pool) = slot.get() else { return };
                pool
            } else {
                slot.get_or_init(Pool::start)
            };
            pool.queue.lock().unwrap().replace(jobs, &s.pending);
            pool.wake.notify_all();
        });
        if s.pending.is_empty() {
            s.drain.stop();
        } else if !s.drain.running() {
            s.drain
                .start(slint::TimerMode::Repeated, DRAIN_TICK, drain_covers);
            return Some(true);
        }
        Some(false)
    });
    if streaming == Some(true) {
        if let Some(f) = ON_WARM_START.with(|h| h.borrow().clone()) {
            f();
        }
    }
}

fn drain_covers() {
    WARM.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(s) = slot.as_mut() else { return };
        let (Some(app), Some(view), Some(cfg)) =
            (s.app.upgrade(), s.view.upgrade(), s.cfg.upgrade())
        else {
            s.drain.stop();
            return;
        };
        let start = Instant::now();
        loop {
            let result = POOL.with(|slot| {
                let pool = slot.get()?;
                let result = pool.queue.lock().unwrap().ready.pop_front();
                if result.is_some() {
                    pool.wake.notify_one();
                }
                result
            });
            let Some((job, pixels)) = result else { break };
            if s.pending.remove(&job) {
                s.first.remove(&job.id);
                if let Some(px) = pixels {
                    let c = cfg.borrow();
                    let games = &c.library.games;
                    if let Some(i) = matching_source(games, &job, s.resident[&job.id].hint) {
                        patch_cover(&view, i, Some(Image::from_rgba8(px)));
                    }
                } else if let Some(entry) = s.resident.get_mut(&job.id) {
                    entry.failed = true;
                }
            }
            if start.elapsed() >= DRAIN_BUDGET {
                break;
            }
        }
        if s.first.is_empty() {
            app.set_warming(false);
        }
        if s.pending.is_empty() {
            s.drain.stop();
        }
    });
}

fn matching_source(games: &[GameEntry], job: &Job, hint: usize) -> Option<usize> {
    source_of(games, job.id, hint).filter(|&i| games[i].icon_path == job.path)
}

fn patch_cover(view: &View, source_i: usize, cover: Option<Image>) {
    if let Some(mut g) = view.games.row_data(source_i) {
        if !g.has_cover && cover.is_none() {
            return;
        }
        g.has_cover = cover.is_some();
        g.cover = cover.unwrap_or_default();
        view.games.set_row_data(source_i, g.clone());
        if let Some(d) = view.display_of(source_i) {
            view.model.set_row_data(d as usize, g);
        }
    }
}

/// Where game `id` sits in `games`: `hint` when it still holds that game,
/// else found by a scan (the library changed since the hint was taken).
pub(crate) fn source_of(games: &[GameEntry], id: Uuid, hint: usize) -> Option<usize> {
    if games.get(hint).is_some_and(|g| g.id == id) {
        return Some(hint);
    }
    games.iter().position(|g| g.id == id)
}

pub(crate) fn cached_to_pixels(art: crate::artcache::CachedArt) -> Pixels {
    Pixels::clone_from_slice(&art.rgba, art.width, art.height)
}

pub(crate) fn decode_rgba(path: &str, max_edge: u32) -> Option<Pixels> {
    crate::artcache::decode_rgba(path, max_edge).map(cached_to_pixels)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game(n: u128) -> GameEntry {
        GameEntry {
            id: Uuid::from_u128(n),
            ..GameEntry::default()
        }
    }

    #[test]
    fn source_of_trusts_a_valid_hint_and_rescans_a_stale_one() {
        let games: Vec<GameEntry> = (1..=4).map(game).collect();
        assert_eq!(source_of(&games, Uuid::from_u128(3), 2), Some(2));
        // A game was removed ahead of it: the hint now names its neighbour.
        let shifted: Vec<GameEntry> = [1, 2, 4].into_iter().map(game).collect();
        assert_eq!(source_of(&shifted, Uuid::from_u128(4), 3), Some(2));
        assert_eq!(source_of(&shifted, Uuid::from_u128(2), 7), Some(1));
        assert_eq!(source_of(&shifted, Uuid::from_u128(3), 2), None);
        assert_eq!(source_of(&[], Uuid::from_u128(1), 0), None);
    }

    #[test]
    fn late_result_follows_a_move_but_never_a_replacement_or_changed_path() {
        let job = Job {
            id: Uuid::from_u128(2),
            path: "old.png".into(),
            epoch: 1,
            edge: 512,
        };
        let mut games = vec![game(2), game(1)];
        games[0].icon_path = job.path.clone();
        assert_eq!(matching_source(&games, &job, 1), Some(0));
        games[0].icon_path = "new.png".into();
        assert_eq!(matching_source(&games, &job, 0), None);
        games.remove(0);
        games[0].icon_path = job.path.clone();
        assert_eq!(matching_source(&games, &job, 0), None);
    }

    #[test]
    fn eviction_releases_both_models_without_resetting_selection() {
        let view = View::new(crate::state::SortMode::Manual);
        view.games.push(crate::Game {
            selected: true,
            ..Default::default()
        });
        view.rebuild();
        patch_cover(&view, 0, Some(Image::default()));
        assert!(view.model.row_data(0).unwrap().has_cover);
        patch_cover(&view, 0, None);
        for model in [&view.games, &view.model] {
            let row = model.row_data(0).unwrap();
            assert!(!row.has_cover);
            assert!(row.selected);
        }
    }

    #[test]
    fn bounded_windows_prioritize_focus_and_the_visible_grid() {
        let map: Vec<_> = (0..10000).rev().collect();
        let wanted = window(&map, 40, (800, 900));
        assert_eq!(&wanted[..3], &[(9959, 512), (9958, 512), (9960, 512)]);
        assert_eq!(wanted[FIRST], (map[800], 256));
        assert_eq!(wanted.len(), MAIN_LIMIT + 100);
        assert!(window(&[], 3, (0, 10)).is_empty());
        assert_eq!(
            window(&[4, 1, 3], 500, (0, 3)),
            vec![(3, 512), (1, 512), (4, 512)]
        );
        let far = window(&map, 9000, (0, usize::MAX));
        assert!(far.len() <= MAIN_LIMIT + GRID_LIMIT);
        assert!(!far.iter().any(|&(i, _)| i == map[40]));
        let bytes: u64 = far
            .iter()
            .map(|&(_, edge)| u64::from(edge).pow(2) * 4)
            .sum();
        assert!(bytes <= (if SMALL { 63 } else { 127 }) * 1024 * 1024);
    }

    #[test]
    fn replaces_queued_work_without_duplicating_active_or_ready_jobs() {
        let jobs: VecDeque<_> = (0..RESULTS + 2)
            .map(|i| Job {
                epoch: 1,
                id: Uuid::from_u128(i as u128),
                path: format!("{i}.png"),
                edge: 512,
            })
            .collect();
        let mut q = Queue {
            jobs: jobs.clone(),
            ..Queue::default()
        };
        for _ in 0..RESULTS {
            assert!(q.take().is_some());
        }
        assert!(q.take().is_none());
        let done = jobs[0].clone();
        q.active.remove(&done);
        q.ready.push_back((done, None));
        assert!(q.take().is_none());
        q.replace(jobs.clone(), &jobs.iter().cloned().collect());
        assert_eq!(q.jobs.len(), 2);
        let last = jobs.back().unwrap().clone();
        q.replace(
            VecDeque::from([last.clone()]),
            &HashSet::from([last.clone()]),
        );
        assert!(q.ready.is_empty());
        assert_eq!(q.take(), Some(last));
    }
}
