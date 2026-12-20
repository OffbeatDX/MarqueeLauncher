use crate::config::Config;
use crate::config::{SORT_MANUAL, SORT_MOST_PLAYED, SORT_RECENT};
use crate::{gamepad, Game, GameKind};
use marquee_asio_shared::{SharedSettings, VolumeShare};
use slint::{Model, VecModel};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SortMode {
    #[default]
    Manual,
    Recent,
    MostPlayed,
}

impl SortMode {
    pub fn from_str(s: &str) -> Self {
        if s == SORT_RECENT {
            SortMode::Recent
        } else if s == SORT_MOST_PLAYED {
            SortMode::MostPlayed
        } else {
            SortMode::Manual
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            SortMode::Manual => SORT_MANUAL,
            SortMode::Recent => SORT_RECENT,
            SortMode::MostPlayed => SORT_MOST_PLAYED,
        }
    }
    pub fn index(self) -> i32 {
        match self {
            SortMode::Manual => 0,
            SortMode::Recent => 1,
            SortMode::MostPlayed => 2,
        }
    }
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => SortMode::Recent,
            2 => SortMode::MostPlayed,
            _ => SortMode::Manual,
        }
    }
}

fn compare_games(mode: SortMode, a: (&str, i32, i32), b: (&str, i32, i32)) -> Ordering {
    match mode {
        SortMode::Manual => Ordering::Equal,
        SortMode::Recent => b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)),
        SortMode::MostPlayed => b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)),
    }
}

#[derive(Clone, Default, PartialEq)]
pub struct Filter {
    pub favorites: bool,
    pub kind: Option<GameKind>,
    pub series: Option<String>,
}

type SelectionHook = Box<dyn Fn(usize)>;

pub struct View {
    pub games: Rc<VecModel<Game>>,
    pub model: Rc<VecModel<Game>>,
    pub map: RefCell<Vec<usize>>,
    /// source index → display index (-1 = filtered out). Kept in sync with `map` by
    /// `rebuild`; makes `display_of` O(1) instead of a linear scan (which turned a
    /// full cover warm into O(n²)).
    pub rev: RefCell<Vec<i32>>,
    pub sort_mode: Cell<SortMode>,
    pub search: RefCell<String>,
    pub filter: RefCell<Filter>,
    /// Display index Shift-click extends from (-1 = the focused tile). Reset by
    /// `rebuild`, since a rebuild can reorder the display.
    pub anchor: Cell<i32>,
    /// How many source rows have `selected` set; `on_selection` hears changes.
    selected_count: Cell<usize>,
    on_selection: RefCell<Option<SelectionHook>>,
}

impl View {
    pub fn new(sort_mode: SortMode) -> Self {
        Self {
            games: Rc::new(VecModel::default()),
            model: Rc::new(VecModel::default()),
            map: RefCell::new(Vec::new()),
            rev: RefCell::new(Vec::new()),
            sort_mode: Cell::new(sort_mode),
            search: RefCell::new(String::new()),
            filter: RefCell::new(Filter::default()),
            anchor: Cell::new(-1),
            selected_count: Cell::new(0),
            on_selection: RefCell::new(None),
        }
    }

    /// Whether a game passes the current search and filter.
    fn passes(&self, g: &Game) -> bool {
        let q = self.search.borrow();
        let f = self.filter.borrow();
        if !q.is_empty() && !g.name.to_lowercase().contains(q.as_str()) {
            return false;
        }
        if f.favorites && !g.favorite {
            return false;
        }
        if f.kind.is_some_and(|k| k != g.kind) {
            return false;
        }
        if let Some(ref s) = f.series {
            if g.series.as_str() != s.as_str() {
                return false;
            }
        }
        true
    }

    /// Whether `g` sorts at or after `prev` (source index `prev_s`) and the
    /// display order's stable tie-break (source order) agrees.
    fn sorts_after(&self, prev: &Game, prev_s: usize, g: &Game, s: usize) -> bool {
        match compare_games(
            self.sort_mode.get(),
            (prev.name.as_str(), prev.last_played, prev.play_seconds),
            (g.name.as_str(), g.last_played, g.play_seconds),
        ) {
            Ordering::Less => true,
            Ordering::Equal => prev_s < s,
            Ordering::Greater => false,
        }
    }

    /// Replace one source row. When the change leaves the displayed set and order
    /// as they are, the displayed row is patched in place, so Slint keeps every
    /// carousel tile instead of re-instantiating them all. Otherwise (the row now
    /// passes or fails the filter, or moves under the sort) it falls back to a
    /// full `rebuild`. Returns whether it rebuilt.
    pub fn update_row(&self, source: usize, g: Game) -> bool {
        let Some(old) = self.games.row_data(source) else {
            return false;
        };
        let shown = self.display_of(source);
        let in_place = match shown {
            // A hidden row stays hidden; a pick on it must go through rebuild's unpick.
            None => !self.passes(&g) && !g.selected,
            Some(d) => {
                let d = d as usize;
                let map = self.map.borrow();
                self.passes(&g)
                    && (d == 0
                        || self
                            .model
                            .row_data(d - 1)
                            .is_some_and(|prev| self.sorts_after(&prev, map[d - 1], &g, source)))
                    && self
                        .model
                        .row_data(d + 1)
                        .is_none_or(|next| self.sorts_after(&g, source, &next, map[d + 1]))
            }
        };
        if !in_place {
            self.games.set_row_data(source, g);
            self.rebuild();
            return true;
        }
        let picked_changed = old.selected != g.selected;
        let on = g.selected;
        self.games.set_row_data(source, g.clone());
        if let Some(d) = shown {
            self.model.set_row_data(d as usize, g);
        }
        if picked_changed {
            let n = self.selected_count.get();
            self.set_selected_count(if on { n + 1 } else { n.saturating_sub(1) });
        }
        false
    }

    pub fn rebuild(&self) {
        let mode = self.sort_mode.get();
        let n = self.games.row_count();

        // Single pass: clone each Game at most once (row_data clones the whole struct, incl.
        // two Image handles), keep those that pass the filter paired with their source index.
        // The comparator then reads cheap key fields rather than cloning two Games per compare.
        let passes = |g: &Game| self.passes(g);
        // A filter that hides a picked game also unpicks it, so a bulk action
        // only ever reaches games on screen.
        let mut hidden_picks = Vec::new();
        let mut kept: Vec<(usize, Game)> = (0..n)
            .filter_map(|i| {
                let g = self.games.row_data(i)?;
                if passes(&g) {
                    Some((i, g))
                } else {
                    if g.selected {
                        hidden_picks.push(i);
                    }
                    None
                }
            })
            .collect();
        for i in hidden_picks {
            if let Some(mut g) = self.games.row_data(i) {
                g.selected = false;
                self.games.set_row_data(i, g);
            }
        }
        let picked = kept.iter().filter(|(_, g)| g.selected).count();

        // Manual order = source order, which the filter already preserves — skip the sort.
        if mode != SortMode::Manual {
            kept.sort_by(|a, b| {
                compare_games(
                    mode,
                    (a.1.name.as_str(), a.1.last_played, a.1.play_seconds),
                    (b.1.name.as_str(), b.1.last_played, b.1.play_seconds),
                )
            });
        }

        let mut map = Vec::with_capacity(kept.len());
        let mut rows = Vec::with_capacity(kept.len());
        for (i, g) in kept {
            map.push(i);
            rows.push(g);
        }
        let mut rev = vec![-1; n];
        for (d, &s) in map.iter().enumerate() {
            rev[s] = d as i32;
        }
        *self.map.borrow_mut() = map;
        *self.rev.borrow_mut() = rev;
        self.model.set_vec(rows);
        self.anchor.set(-1);
        self.set_selected_count(picked);
        // Filtering or sorting can change every visible tile without moving focus.
        crate::ui_model::refresh_covers();
    }

    /// Rebuild, keeping the focus on the same game: `focused` is its source
    /// index from before the rebuild. Returns where that game is displayed
    /// now, or None when it's no longer shown (or there was none), leaving
    /// the fallback to the caller. A display index alone would name a
    /// different game once the filter or search changes.
    pub fn rebuild_keeping(&self, focused: Option<usize>) -> Option<i32> {
        self.rebuild();
        focused.and_then(|s| self.display_of(s))
    }

    /// Called with the new count whenever the number of picked games changes.
    pub fn on_selection(&self, f: impl Fn(usize) + 'static) {
        *self.on_selection.borrow_mut() = Some(Box::new(f));
    }

    #[cfg(test)]
    pub fn selected_count(&self) -> usize {
        self.selected_count.get()
    }

    fn set_selected_count(&self, n: usize) {
        if self.selected_count.replace(n) != n {
            if let Some(f) = self.on_selection.borrow().as_ref() {
                f(n);
            }
        }
    }

    /// Pick or unpick one game by source index, patching the displayed row in
    /// place rather than rebuilding.
    pub fn set_selected(&self, source: usize, on: bool) {
        let Some(mut g) = self.games.row_data(source) else {
            return;
        };
        if g.selected == on {
            return;
        }
        g.selected = on;
        self.games.set_row_data(source, g.clone());
        if let Some(d) = self.display_of(source) {
            self.model.set_row_data(d as usize, g);
        }
        let n = self.selected_count.get();
        self.set_selected_count(if on { n + 1 } else { n.saturating_sub(1) });
    }

    /// Source indices of the picked games, in library order.
    pub fn selected_sources(&self) -> Vec<usize> {
        (0..self.games.row_count())
            .filter(|&i| self.games.row_data(i).is_some_and(|g| g.selected))
            .collect()
    }

    pub fn clear_selection(&self) {
        for i in self.selected_sources() {
            self.set_selected(i, false);
        }
    }

    pub fn source_index(&self, display: i32) -> Option<usize> {
        if display < 0 {
            return None;
        }
        self.map.borrow().get(display as usize).copied()
    }

    pub fn display_of(&self, source: usize) -> Option<i32> {
        self.rev.borrow().get(source).copied().filter(|&d| d >= 0)
    }

    pub fn is_filtered(&self) -> bool {
        !self.search.borrow().is_empty() || *self.filter.borrow() != Filter::default()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LaunchPhase {
    Config,
    Waiting,
    Playing,
    Stopping,
}

pub struct Running {
    pub game_id: uuid::Uuid,
    pub ticket: uuid::Uuid,
    pub phase: LaunchPhase,
    pub stop: std::sync::mpsc::Sender<crate::launch::Stop>,
    pub can_stop: bool,
    pub restore_rotation: Option<crate::display::Rotation>,
}

#[derive(Default)]
pub struct Relaunch {
    pub game_id: Option<uuid::Uuid>,
    pub attempts: u32,
    pub pending: Option<uuid::Uuid>,
}

#[derive(Clone)]
pub struct State {
    pub cfg: Rc<RefCell<Config>>,
    pub view: Rc<View>,
    pub pid_state: Arc<Mutex<Option<Running>>>,
    pub editing_server_id: Rc<Cell<Option<uuid::Uuid>>>,
    pub editing_game_id: Rc<Cell<Option<uuid::Uuid>>>,
    pub gp_shared: Arc<Mutex<gamepad::Shared>>,
    pub can_stop: Arc<AtomicBool>,
    pub relaunch: Arc<Mutex<Relaunch>>,
    /// Live volume block the running driver reads. Created once here and held
    /// for the process lifetime: the shared section dies with its last handle,
    /// so the launcher holding one is what lets a game pick up levels set before
    /// it launched. `None` if the mapping couldn't be created — the driver then
    /// falls back to the levels written into `asio.json`.
    pub volume: Rc<Option<VolumeShare>>,
    /// ASIO settings, shared with the standalone tray app via
    /// `asio-settings.json`. Not part of `cfg`: the tray app can't find the
    /// launcher's portable config dir, so these have to live somewhere both
    /// can compute. Changes made by the tray arrive through
    /// `SharedSettings::poll` on the timer in `wiring::asio`.
    pub asio: Arc<SharedSettings>,
}

impl State {
    pub fn new(cfg: Config, asio: SharedSettings) -> Self {
        let volume = asio.open_volume();
        Self::with_volume(cfg, asio, volume)
    }

    pub(crate) fn with_volume(
        cfg: Config,
        asio: SharedSettings,
        volume: Option<VolumeShare>,
    ) -> Self {
        let gp_shared = Arc::new(Mutex::new(gamepad::Shared {
            profiles: gamepad::parse_profiles(&cfg.settings.bindings.controllers),
            ..Default::default()
        }));
        let view = Rc::new(View::new(SortMode::from_str(&cfg.settings.sort_mode)));
        let cfg = Rc::new(RefCell::new(cfg));

        Self {
            cfg,
            view,
            pid_state: Arc::new(Mutex::new(None)),
            editing_server_id: Rc::new(Cell::new(None)),
            editing_game_id: Rc::new(Cell::new(None)),
            gp_shared,
            can_stop: Arc::new(AtomicBool::new(true)),
            relaunch: Arc::new(Mutex::new(Relaunch::default())),
            volume: Rc::new(volume),
            asio: Arc::new(asio),
        }
    }
}

/// Persist a volume change and push it to the running driver in one step, and
/// return the clamped percentage the caller should echo back to the UI.
///
/// The shared block is what makes the change audible immediately; the settings
/// write is what makes it survive a restart and what the tray app picks up.
/// That write is debounced onto a background thread — a fader drag would
/// otherwise be a file write per mouse-move — so failures surface later through
/// `SharedSettings::take_error`, not from here.
pub(crate) fn set_volume(
    asio: &SharedSettings,
    volume: &Option<VolumeShare>,
    output: bool,
    percent: i32,
) -> i32 {
    asio.set_volume(volume.as_ref(), output, percent) as i32
}

/// Push the current levels into the live block. Used when the *other* app
/// changed them: the file is already right, but a running driver only ever
/// reads the shared block.
pub(crate) fn publish_volume(asio: &SharedSettings, volume: &Option<VolumeShare>) {
    if let Some(v) = volume {
        asio.publish_volume(v);
    }
}

pub(crate) fn toggle_clock_12h(cfg: &Rc<RefCell<Config>>) -> (bool, Result<(), String>) {
    let mut c = cfg.borrow_mut();
    c.settings.clock_12h = !c.settings.clock_12h;
    let r = c.queue_settings();
    (c.settings.clock_12h, r)
}

pub(crate) fn mutate_settings(
    cfg: &Rc<RefCell<Config>>,
    f: impl FnOnce(&mut Config),
) -> Result<(), String> {
    let mut c = cfg.borrow_mut();
    f(&mut c);
    c.queue_settings()
}

pub(crate) fn mutate_library(
    cfg: &Rc<RefCell<Config>>,
    f: impl FnOnce(&mut Config),
) -> Result<(), String> {
    let mut c = cfg.borrow_mut();
    f(&mut c);
    c.queue_library()
}

pub(crate) fn mutate_library_and_stats(
    cfg: &Rc<RefCell<Config>>,
    f: impl FnOnce(&mut Config),
) -> Result<(), String> {
    let mut c = cfg.borrow_mut();
    f(&mut c);
    c.queue_library()?;
    c.queue_stats()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_mode_string_and_index_round_trip() {
        for m in [SortMode::Manual, SortMode::Recent, SortMode::MostPlayed] {
            assert_eq!(SortMode::from_str(m.as_str()), m);
            assert_eq!(SortMode::from_index(m.index()), m);
        }
        assert_eq!(SortMode::from_str("bogus"), SortMode::Manual);
        assert_eq!(SortMode::from_index(9), SortMode::Manual);
    }

    fn order<'a>(mode: SortMode, items: &[(&'a str, i32, i32)]) -> Vec<&'a str> {
        let mut v = items.to_vec();
        v.sort_by(|x, y| compare_games(mode, *x, *y));
        v.into_iter().map(|(n, _, _)| n).collect()
    }

    #[test]
    fn manual_keeps_source_order() {
        let items = [("b", 5, 1), ("a", 1, 9), ("c", 3, 3)];
        assert_eq!(order(SortMode::Manual, &items), vec!["b", "a", "c"]);
    }

    #[test]
    fn recent_sorts_by_last_played_desc() {
        let items = [("old", 10, 0), ("new", 30, 0), ("mid", 20, 0)];
        assert_eq!(order(SortMode::Recent, &items), vec!["new", "mid", "old"]);
    }

    #[test]
    fn most_played_sorts_by_playtime_desc_then_name() {
        let items = [("a", 0, 5), ("b", 0, 50), ("c", 0, 50)];
        assert_eq!(order(SortMode::MostPlayed, &items), vec!["b", "c", "a"]);
    }

    fn mk_game(name: &str, series: &str, favorite: bool, kind: GameKind) -> Game {
        Game {
            name: name.into(),
            series: series.into(),
            favorite,
            kind,
            ..Default::default()
        }
    }

    fn view_of(games: Vec<Game>) -> View {
        let v = View::new(SortMode::Manual);
        v.games.set_vec(games);
        v
    }

    fn names(v: &View) -> Vec<String> {
        (0..v.model.row_count())
            .map(|i| v.model.row_data(i).unwrap().name.to_string())
            .collect()
    }

    #[test]
    fn favorites_filter_keeps_only_favorites() {
        let v = view_of(vec![
            mk_game("a", "IIDX", true, GameKind::Spice),
            mk_game("b", "SDVX", false, GameKind::Spice),
            mk_game("c", "DDR", true, GameKind::Spice),
        ]);
        v.filter.borrow_mut().favorites = true;
        v.rebuild();
        assert_eq!(names(&v), vec!["a", "c"]);
    }

    #[test]
    fn kind_filter_matches_spice_vs_others() {
        let v = view_of(vec![
            mk_game("spice", "IIDX", false, GameKind::Spice),
            mk_game("gen", "GAME", false, GameKind::Generic),
            mk_game("sega", "GAME", false, GameKind::Segatools),
            mk_game("steam", "GAME", false, GameKind::Steam),
        ]);
        v.filter.borrow_mut().kind = Some(GameKind::Spice);
        v.rebuild();
        assert_eq!(names(&v), vec!["spice"]);
        v.filter.borrow_mut().kind = Some(GameKind::Segatools);
        v.rebuild();
        assert_eq!(names(&v), vec!["sega"]);
    }

    #[test]
    fn series_and_search_combine() {
        let v = view_of(vec![
            mk_game("beatmania IIDX", "IIDX", false, GameKind::Spice),
            mk_game("IIDX INFINITAS", "IIDX", false, GameKind::Spice),
            mk_game("SOUND VOLTEX", "SDVX", false, GameKind::Spice),
        ]);
        v.filter.borrow_mut().series = Some("IIDX".into());
        *v.search.borrow_mut() = "infinitas".into();
        v.rebuild();
        assert_eq!(names(&v), vec!["IIDX INFINITAS"]);
    }

    #[test]
    fn is_filtered_reflects_search_and_filter() {
        let v = view_of(vec![mk_game("a", "IIDX", false, GameKind::Spice)]);
        assert!(!v.is_filtered());
        v.filter.borrow_mut().favorites = true;
        assert!(v.is_filtered());
        v.filter.borrow_mut().favorites = false;
        assert!(!v.is_filtered());
        *v.search.borrow_mut() = "a".into();
        assert!(v.is_filtered());
    }

    fn picked(v: &View) -> Vec<String> {
        (0..v.model.row_count())
            .map(|i| v.model.row_data(i).unwrap())
            .filter(|g| g.selected)
            .map(|g| g.name.to_string())
            .collect()
    }

    #[test]
    fn set_selected_patches_rows_and_counts() {
        let v = view_of(vec![
            mk_game("a", "IIDX", false, GameKind::Spice),
            mk_game("b", "SDVX", false, GameKind::Spice),
            mk_game("c", "IIDX", false, GameKind::Spice),
        ]);
        v.rebuild();
        let heard = Rc::new(Cell::new(usize::MAX));
        let h = heard.clone();
        v.on_selection(move |n| h.set(n));
        v.set_selected(0, true);
        v.set_selected(2, true);
        v.set_selected(2, true);
        assert_eq!(v.selected_count(), 2);
        assert_eq!(heard.get(), 2);
        assert_eq!(picked(&v), vec!["a", "c"]);
        assert_eq!(v.selected_sources(), vec![0, 2]);
        v.clear_selection();
        assert_eq!(v.selected_count(), 0);
        assert_eq!(heard.get(), 0);
        assert!(picked(&v).is_empty());
    }

    #[test]
    fn filtering_out_a_picked_game_unpicks_it() {
        let v = view_of(vec![
            mk_game("a", "IIDX", false, GameKind::Spice),
            mk_game("b", "SDVX", false, GameKind::Spice),
        ]);
        v.rebuild();
        v.set_selected(0, true);
        v.set_selected(1, true);
        v.filter.borrow_mut().series = Some("SDVX".into());
        v.rebuild();
        assert_eq!(v.selected_count(), 1);
        assert_eq!(picked(&v), vec!["b"]);
        // Clearing the filter doesn't bring the hidden pick back.
        *v.filter.borrow_mut() = Filter::default();
        v.rebuild();
        assert_eq!(v.selected_sources(), vec![1]);
    }

    #[test]
    fn focus_follows_the_game_across_search_and_filter_changes() {
        let v = view_of(vec![
            mk_game("alpha", "IIDX", false, GameKind::Spice),
            mk_game("beta", "SDVX", true, GameKind::Spice),
            mk_game("gamma", "IIDX", true, GameKind::Spice),
        ]);
        v.rebuild();
        // Searching narrows to "gamma", now shown first.
        *v.search.borrow_mut() = "gam".into();
        assert_eq!(v.rebuild_keeping(Some(2)), Some(0));
        // Clearing the search: display index 0 is "alpha" now, but the focus
        // stays on "gamma" where it sits in the full list.
        let focused = v.source_index(0);
        v.search.borrow_mut().clear();
        assert_eq!(v.rebuild_keeping(focused), Some(2));
        // A filter chip that keeps it shown moves the focus with it...
        v.filter.borrow_mut().favorites = true;
        assert_eq!(v.rebuild_keeping(Some(2)), Some(1));
        // ...one that hides it leaves the fallback to the caller.
        v.filter.borrow_mut().series = Some("SDVX".into());
        assert_eq!(v.rebuild_keeping(Some(2)), None);
        assert_eq!(v.rebuild_keeping(None), None);
    }

    #[test]
    fn rebuild_keeps_picks_and_resets_anchor() {
        let v = view_of(vec![
            mk_game("b", "IIDX", false, GameKind::Spice),
            mk_game("a", "IIDX", false, GameKind::Spice),
        ]);
        v.rebuild();
        v.set_selected(0, true);
        v.anchor.set(0);
        v.sort_mode.set(SortMode::Recent);
        v.rebuild();
        assert_eq!(picked(&v), vec!["b"]);
        assert_eq!(v.selected_count(), 1);
        assert_eq!(v.anchor.get(), -1);
    }

    /// The index vectors match what a from-scratch rebuild would produce.
    fn assert_indexes_consistent(v: &View) {
        let map = v.map.borrow().clone();
        let rev = v.rev.borrow().clone();
        assert_eq!(map.len(), v.model.row_count());
        assert_eq!(rev.len(), v.games.row_count());
        for (d, &s) in map.iter().enumerate() {
            assert_eq!(rev[s], d as i32);
            assert_eq!(
                v.model.row_data(d).unwrap().name,
                v.games.row_data(s).unwrap().name
            );
        }
        assert_eq!(rev.iter().filter(|&&d| d >= 0).count(), map.len());
        let names_now = names(v);
        v.rebuild();
        assert_eq!(*v.map.borrow(), map);
        assert_eq!(*v.rev.borrow(), rev);
        assert_eq!(names(v), names_now);
    }

    fn played(name: &str, last: i32, secs: i32) -> Game {
        Game {
            name: name.into(),
            last_played: last,
            play_seconds: secs,
            ..Default::default()
        }
    }

    #[test]
    fn update_row_patches_in_place_when_order_holds() {
        let v = view_of(vec![
            mk_game("a", "IIDX", false, GameKind::Spice),
            mk_game("b", "SDVX", false, GameKind::Spice),
            mk_game("c", "DDR", false, GameKind::Spice),
        ]);
        v.rebuild();
        v.anchor.set(1);
        let mut g = v.games.row_data(1).unwrap();
        g.favorite = true;
        assert!(!v.update_row(1, g));
        assert!(v.model.row_data(1).unwrap().favorite);
        assert!(v.games.row_data(1).unwrap().favorite);
        // In place: the shift-click anchor survives (a rebuild resets it).
        assert_eq!(v.anchor.get(), 1);
        assert_indexes_consistent(&v);
    }

    #[test]
    fn update_row_rebuilds_when_favorites_filter_drops_the_row() {
        let v = view_of(vec![
            mk_game("a", "IIDX", true, GameKind::Spice),
            mk_game("b", "SDVX", true, GameKind::Spice),
            mk_game("c", "DDR", false, GameKind::Spice),
        ]);
        v.filter.borrow_mut().favorites = true;
        v.rebuild();
        let mut g = v.games.row_data(0).unwrap();
        g.favorite = false;
        assert!(v.update_row(0, g));
        assert_eq!(names(&v), vec!["b"]);
        assert_eq!(v.display_of(0), None);
        assert_eq!(v.display_of(1), Some(0));
        assert_indexes_consistent(&v);

        // And back: a hidden row that now passes is brought in by a rebuild.
        let mut g = v.games.row_data(2).unwrap();
        g.favorite = true;
        assert!(v.update_row(2, g));
        assert_eq!(names(&v), vec!["b", "c"]);
        assert_indexes_consistent(&v);

        // A hidden row that still fails is patched without a rebuild.
        let mut g = v.games.row_data(0).unwrap();
        g.series = "DDR".into();
        assert!(!v.update_row(0, g));
        assert_eq!(v.games.row_data(0).unwrap().series, "DDR");
        assert_indexes_consistent(&v);
    }

    #[test]
    fn update_row_under_recent_sort() {
        let v = view_of(vec![
            played("a", 10, 0),
            played("b", 30, 0),
            played("c", 20, 0),
        ]);
        v.sort_mode.set(SortMode::Recent);
        v.rebuild();
        assert_eq!(names(&v), vec!["b", "c", "a"]);

        // Playing the most recent game again keeps it first: in place.
        let mut g = v.games.row_data(1).unwrap();
        g.last_played = 40;
        assert!(!v.update_row(1, g));
        assert_eq!(names(&v), vec!["b", "c", "a"]);
        assert_indexes_consistent(&v);

        // Playing the oldest moves it to the front: rebuild.
        let mut g = v.games.row_data(0).unwrap();
        g.last_played = 50;
        assert!(v.update_row(0, g));
        assert_eq!(names(&v), vec!["a", "b", "c"]);
        assert_eq!(v.display_of(0), Some(0));
        assert_eq!(v.display_of(2), Some(2));
        assert_indexes_consistent(&v);
    }

    #[test]
    fn update_row_under_most_played_with_ties() {
        // Equal keys and names fall back to source order; a tie that would swap
        // two rows must rebuild.
        let v = view_of(vec![
            played("x", 0, 5),
            played("x", 0, 5),
            played("y", 0, 1),
        ]);
        v.sort_mode.set(SortMode::MostPlayed);
        v.rebuild();
        assert_eq!(*v.map.borrow(), vec![0, 1, 2]);

        let mut g = v.games.row_data(1).unwrap();
        g.play_seconds = 6;
        assert!(v.update_row(1, g));
        assert_eq!(*v.map.borrow(), vec![1, 0, 2]);
        assert_indexes_consistent(&v);

        let mut g = v.games.row_data(2).unwrap();
        g.play_seconds = 4;
        assert!(!v.update_row(2, g));
        assert_eq!(*v.map.borrow(), vec![1, 0, 2]);
        assert_indexes_consistent(&v);
    }

    #[test]
    fn update_row_rename_under_search_and_manual_order() {
        let v = view_of(vec![
            mk_game("alpha", "IIDX", false, GameKind::Spice),
            mk_game("beta", "IIDX", false, GameKind::Spice),
            mk_game("alps", "IIDX", false, GameKind::Spice),
        ]);
        *v.search.borrow_mut() = "al".into();
        v.rebuild();
        assert_eq!(names(&v), vec!["alpha", "alps"]);
        // Still matches: patched where it sits (manual order never moves).
        let mut g = v.games.row_data(2).unwrap();
        g.name = "alpine".into();
        assert!(!v.update_row(2, g));
        assert_eq!(names(&v), vec!["alpha", "alpine"]);
        assert_indexes_consistent(&v);
        // No longer matches: rebuilt out.
        let mut g = v.games.row_data(0).unwrap();
        g.name = "omega".into();
        assert!(v.update_row(0, g));
        assert_eq!(names(&v), vec!["alpine"]);
        assert_indexes_consistent(&v);
    }

    #[test]
    fn update_row_keeps_selected_count_in_step() {
        let v = view_of(vec![
            mk_game("a", "IIDX", false, GameKind::Spice),
            mk_game("b", "IIDX", false, GameKind::Spice),
        ]);
        v.rebuild();
        let mut g = v.games.row_data(0).unwrap();
        g.selected = true;
        assert!(!v.update_row(0, g));
        assert_eq!(v.selected_count(), 1);
        assert_eq!(picked(&v), vec!["a"]);
        let mut g = v.games.row_data(0).unwrap();
        g.selected = false;
        v.update_row(0, g);
        assert_eq!(v.selected_count(), 0);
    }

    #[test]
    fn update_row_out_of_range_is_ignored() {
        let v = view_of(vec![mk_game("a", "IIDX", false, GameKind::Spice)]);
        v.rebuild();
        assert!(!v.update_row(5, mk_game("z", "", false, GameKind::Spice)));
        assert_eq!(names(&v), vec!["a"]);
    }
}
