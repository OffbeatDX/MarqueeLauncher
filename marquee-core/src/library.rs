//! Pure library indexing, series badges, sorting, filtering, and cover warm
//! ordering shared across main window, marquee window, and scanner.

use crate::config::{Config, GameEntry, SORT_MANUAL, SORT_MOST_PLAYED, SORT_RECENT};
use crate::palette::Rgb;
use std::collections::{BTreeMap, HashSet};
use uuid::Uuid;

/// Covers on either side of the focused tile that must arrive before the splash
/// screen lifts.
pub const FIRST_SCREEN_EACH_SIDE: usize = 7;

pub const SORT_NAMES: &[&str] = &["Manual", "Recently played", "Most played"];

/// Launch mechanism of a game entry, following `launch.rs` precedence.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub enum GameKind {
    #[default]
    Spice,
    Segatools,
    Steam,
    Generic,
}

impl GameKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Spice => "Spice2x",
            Self::Segatools => "Segatools",
            Self::Steam => "Steam",
            Self::Generic => "Generic",
        }
    }
}

pub fn game_kind(g: &GameEntry) -> GameKind {
    if g.generic {
        GameKind::Generic
    } else if g.segatools {
        GameKind::Segatools
    } else if g.steam_appid > 0 {
        GameKind::Steam
    } else {
        GameKind::Spice
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum SortMode {
    #[default]
    Manual,
    Recent,
    MostPlayed,
}

impl SortMode {
    pub fn parse(s: &str) -> Self {
        if s == SORT_RECENT {
            Self::Recent
        } else if s == SORT_MOST_PLAYED {
            Self::MostPlayed
        } else {
            Self::Manual
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => SORT_MANUAL,
            Self::Recent => SORT_RECENT,
            Self::MostPlayed => SORT_MOST_PLAYED,
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Manual => 0,
            Self::Recent => 1,
            Self::MostPlayed => 2,
        }
    }

    pub fn from_index(i: usize) -> Self {
        match i {
            1 => Self::Recent,
            2 => Self::MostPlayed,
            _ => Self::Manual,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct Filter {
    pub favorites: bool,
    pub kind: Option<GameKind>,
    pub series: Option<String>,
}

impl Filter {
    pub fn is_empty(&self) -> bool {
        !self.favorites && self.kind.is_none() && self.series.is_none()
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ChipKind {
    All,
    Favorites,
    Series(String),
    Kind(GameKind),
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct FilterChip {
    pub kind: ChipKind,
    pub label: String,
    pub rgb: Rgb,
    pub count: usize,
}

pub fn series_info(name: &str) -> (String, Rgb) {
    let (label, rgb, _) = series_info_full(name);
    (label, rgb)
}

pub fn known_series(name: &str) -> Option<(String, Rgb)> {
    let (label, rgb, known) = series_info_full(name);
    known.then_some((label, rgb))
}

/// Series badge label and fallback RGB tint for a game entry: matched series
/// keyword wins regardless of launch kind.
pub fn resolved_series(g: &GameEntry) -> (String, Rgb) {
    let (label, rgb, known) = series_info_full(&g.name);
    let badge = match game_kind(g) {
        _ if known => label,
        GameKind::Generic => "GENERIC".to_string(),
        GameKind::Segatools => "SEGATOOLS".to_string(),
        GameKind::Steam => "STEAM".to_string(),
        GameKind::Spice => label,
    };
    (badge, rgb)
}

fn series_info_full(name: &str) -> (String, Rgb, bool) {
    thread_local! {
        static CACHE: std::cell::RefCell<std::collections::HashMap<String, (String, Rgb, bool)>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    if let Some(hit) = CACHE.with(|c| c.borrow().get(name).cloned()) {
        return hit;
    }
    let computed = series_info_compute(name);
    CACHE.with(|c| c.borrow_mut().insert(name.to_string(), computed.clone()));
    computed
}

fn series_info_compute(name: &str) -> (String, Rgb, bool) {
    const SERIES: &[(&[&str], &str, Rgb)] = &[
        (
            &["ldj", "tdj", "iidx", "beatmania"],
            "IIDX",
            (0x4d, 0x7b, 0xff),
        ),
        (&["kfc", "sdvx", "voltex"], "SDVX", (0xff, 0x4d, 0xb8)),
        (&["m39", "pop'n", "popn"], "POP'N", (0xff, 0xcf, 0x2a)),
        (&["l44", "jubeat"], "JUBEAT", (0xff, 0x8a, 0x00)),
        (
            &["mdx", "ddr", "dance dance", "dancedance"],
            "DDR",
            (0xff, 0x3d, 0x5a),
        ),
        (
            &["gitadora", "guitarfreaks", "drummania"],
            "GITADORA",
            (0xff, 0x55, 0x00),
        ),
        (
            &["pan", "nostalgia", "nost"],
            "NOSTALGIA",
            (0x00, 0xc2, 0x9a),
        ),
        (
            &["rec", "dancerush", "dance rush", "drs"],
            "DANCERUSH",
            (0x00, 0xe0, 0xff),
        ),
        (&["museca"], "MUSECA", (0x8e, 0x66, 0xff)),
        (
            &["ujk", "ccj", "chase chase jokers", "jokers"],
            "CCJ",
            (0x66, 0xa8, 0xff),
        ),
        (
            &["xif", "polaris chord", "polaris"],
            "POLARIS",
            (0x7a, 0x5c, 0xff),
        ),
        (
            &["vfg", "mahjong fight girl", "mahjong"],
            "MAHJONG",
            (0xff, 0x6f, 0x91),
        ),
    ];
    let n = name.to_lowercase();
    for (keys, label, color) in SERIES {
        if keys.iter().any(|k| n.contains(k)) {
            return (label.to_string(), *color, true);
        }
    }
    // Deterministic, muted-vivid fallback palette for games that don't match a
    // known arcade series so un-arted tiles look distinct rather than uniform grey.
    const FALLBACK_TINTS: &[Rgb] = &[
        (0x3a, 0x86, 0xff), // cobalt
        (0x2e, 0xc4, 0xb6), // teal
        (0x83, 0x38, 0xec), // violet
        (0xe0, 0x56, 0x8b), // rose
        (0xe8, 0x8d, 0x38), // amber
        (0x38, 0xb0, 0x70), // emerald
        (0x48, 0x95, 0xef), // sky
        (0xc7, 0x5c, 0xd8), // orchid
    ];
    let hash = n.bytes().fold(0x811c_9dc5u32, |acc, b| {
        acc.wrapping_mul(0x0100_0193) ^ u32::from(b)
    });
    let rgb = FALLBACK_TINTS[(hash as usize) % FALLBACK_TINTS.len()];
    let first = name.split_whitespace().next().unwrap_or("GAME");
    (first.to_uppercase().chars().take(10).collect(), rgb, false)
}

pub fn monogram(name: &str) -> String {
    name.chars()
        .find(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

pub fn banner_path(g: &GameEntry) -> &str {
    match g.banner.as_deref() {
        Some(b) if !b.trim().is_empty() => b,
        _ => &g.icon_path,
    }
}

/// Normalize a path for case-insensitive / slash-insensitive duplicate matching.
pub fn norm_path(p: &str) -> String {
    let mut s = p.trim().replace('\\', "/").to_lowercase();
    while s.ends_with('/') {
        s.pop();
    }
    s
}

/// Source indices in the order covers should decode: displayed games by
/// distance from `focused` (ties go right first), then hidden games in source
/// order. Second tuple field is the count making up the first screenful.
pub fn warm_order(map: &[usize], total: usize, focused: usize) -> (Vec<usize>, usize) {
    let shown = map.len();
    let f = if shown == 0 {
        0
    } else {
        focused.min(shown - 1)
    };
    let mut display: Vec<usize> = (0..shown).collect();
    display.sort_by_key(|&d| (d.abs_diff(f), d < f));
    let mut seen = vec![false; total];
    let mut order = Vec::with_capacity(total);
    for d in display {
        let s = map[d];
        if s < total && !seen[s] {
            seen[s] = true;
            order.push(s);
        }
    }
    let first = order.len().min(FIRST_SCREEN_EACH_SIDE * 2 + 1);
    order.extend((0..total).filter(|&s| !seen[s]));
    (order, first)
}

/// Source-to-display index projection with search, filter, sort, and bulk selection.
pub struct LibraryView {
    /// Display index -> source index in `Config::library.games`.
    pub map: Vec<usize>,
    /// Source index -> display index (`-1` when filtered out).
    pub rev: Vec<i32>,
    pub sort_mode: SortMode,
    pub search: String,
    pub filter: Filter,
    /// Multi-selected game UUIDs among currently displayed entries.
    pub selected: HashSet<Uuid>,
    /// Display anchor index for Shift+Click range selection.
    pub anchor: Option<usize>,
}

impl LibraryView {
    pub fn new(sort_mode: SortMode) -> Self {
        Self {
            map: Vec::new(),
            rev: Vec::new(),
            sort_mode,
            search: String::new(),
            filter: Filter::default(),
            selected: HashSet::new(),
            anchor: None,
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn display_of(&self, source: usize) -> Option<usize> {
        let d = *self.rev.get(source)?;
        (d >= 0).then_some(d as usize)
    }

    pub fn source_of(&self, display: usize) -> Option<usize> {
        self.map.get(display).copied()
    }

    pub fn selected_count(&self) -> usize {
        self.selected.len()
    }

    pub fn passes(&self, g: &GameEntry) -> bool {
        if !self.search.trim().is_empty()
            && !g
                .name
                .to_lowercase()
                .contains(&self.search.trim().to_lowercase())
        {
            return false;
        }
        if self.filter.favorites && !g.favorite {
            return false;
        }
        if self.filter.kind.is_some_and(|k| k != game_kind(g)) {
            return false;
        }
        if let Some(ref want) = self.filter.series {
            let (series, _) = resolved_series(g);
            if &series != want {
                return false;
            }
        }
        true
    }

    /// Recompute `map` and `rev` from `cfg`, dropping selections that were
    /// filtered out.
    pub fn rebuild(&mut self, cfg: &Config) {
        let games = &cfg.library.games;
        let mut kept: Vec<usize> = games
            .iter()
            .enumerate()
            .filter_map(|(i, g)| self.passes(g).then_some(i))
            .collect();

        if self.sort_mode != SortMode::Manual {
            kept.sort_by(|&a, &b| {
                let ga = &games[a];
                let gb = &games[b];
                let sa = cfg.stats_of(ga.id);
                let sb = cfg.stats_of(gb.id);
                let primary = match self.sort_mode {
                    SortMode::Manual => std::cmp::Ordering::Equal,
                    SortMode::Recent => sb
                        .last_played
                        .cmp(&sa.last_played)
                        .then_with(|| ga.name.to_lowercase().cmp(&gb.name.to_lowercase())),
                    SortMode::MostPlayed => sb
                        .play_seconds
                        .cmp(&sa.play_seconds)
                        .then_with(|| ga.name.to_lowercase().cmp(&gb.name.to_lowercase())),
                };
                primary.then_with(|| a.cmp(&b))
            });
        }

        let mut rev = vec![-1i32; games.len()];
        for (d, &s) in kept.iter().enumerate() {
            rev[s] = d as i32;
        }
        let visible_ids: HashSet<Uuid> = kept.iter().map(|&s| games[s].id).collect();
        self.selected.retain(|id| visible_ids.contains(id));
        self.map = kept;
        self.rev = rev;
        self.anchor = None;
    }

    /// Rebuild keeping focus on the same game source index if still visible.
    pub fn rebuild_keeping_focus(&mut self, cfg: &Config, focused_source: Option<usize>) -> usize {
        self.rebuild(cfg);
        focused_source.and_then(|s| self.display_of(s)).unwrap_or(0)
    }

    pub fn build_chips(&self, games: &[GameEntry]) -> Vec<FilterChip> {
        let mut chips = Vec::new();
        chips.push(FilterChip {
            kind: ChipKind::All,
            label: "All".into(),
            rgb: (0x90, 0xa4, 0xae),
            count: games.len(),
        });
        let favs = games.iter().filter(|g| g.favorite).count();
        if favs > 0 {
            chips.push(FilterChip {
                kind: ChipKind::Favorites,
                label: "Favorites".into(),
                rgb: crate::config::FAVORITE_RGB,
                count: favs,
            });
        }

        let mut series_counts: BTreeMap<String, (Rgb, usize)> = BTreeMap::new();
        let mut kind_counts: [usize; 4] = [0; 4];
        for g in games {
            if let Some((label, rgb)) = known_series(&g.name) {
                let entry = series_counts.entry(label).or_insert((rgb, 0));
                entry.1 += 1;
            }
            let ki = match game_kind(g) {
                GameKind::Spice => 0,
                GameKind::Segatools => 1,
                GameKind::Steam => 2,
                GameKind::Generic => 3,
            };
            kind_counts[ki] += 1;
        }

        for (label, (rgb, count)) in series_counts {
            if count > 0 {
                chips.push(FilterChip {
                    kind: ChipKind::Series(label.clone()),
                    label,
                    rgb,
                    count,
                });
            }
        }
        for (idx, kind) in [
            GameKind::Spice,
            GameKind::Segatools,
            GameKind::Steam,
            GameKind::Generic,
        ]
        .into_iter()
        .enumerate()
        {
            let count = kind_counts[idx];
            if count > 0 {
                chips.push(FilterChip {
                    kind: ChipKind::Kind(kind),
                    label: kind.label().into(),
                    rgb: (0x78, 0x90, 0x9c),
                    count,
                });
            }
        }
        chips
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{GameStats, Library, Stats};

    fn game(name: &str) -> GameEntry {
        GameEntry {
            id: Uuid::new_v4(),
            name: name.into(),
            ..GameEntry::default()
        }
    }

    #[test]
    fn game_kind_follows_launch_precedence() {
        let base = GameEntry::default();
        assert_eq!(game_kind(&base), GameKind::Spice);
        let steam = GameEntry {
            steam_appid: 570,
            ..GameEntry::default()
        };
        assert_eq!(game_kind(&steam), GameKind::Steam);
        let sega = GameEntry {
            segatools: true,
            ..steam.clone()
        };
        assert_eq!(game_kind(&sega), GameKind::Segatools);
        let gen = GameEntry {
            generic: true,
            ..sega
        };
        assert_eq!(game_kind(&gen), GameKind::Generic);
    }

    #[test]
    fn warm_order_starts_at_focus_and_fans_out() {
        let map: Vec<usize> = (0..6).collect();
        let (order, first) = warm_order(&map, 6, 2);
        assert_eq!(order, vec![2, 3, 1, 4, 0, 5]);
        assert_eq!(first, 6);
    }

    #[test]
    fn warm_order_follows_display_then_hidden() {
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
        assert_eq!(first, FIRST_SCREEN_EACH_SIDE * 2 + 1);
        let (order, first) = warm_order(&[], 3, 0);
        assert_eq!(order, vec![0, 1, 2]);
        assert_eq!(first, 0);
    }

    #[test]
    fn rebuild_sorts_filters_and_drops_hidden_selections() {
        let mut g1 = game("beatmania IIDX");
        g1.favorite = true;
        let g2 = game("Sound Voltex");
        let g3 = game("Generic App");
        let mut stats = Stats::default();
        stats.games.insert(
            g1.id,
            GameStats {
                play_seconds: 100,
                last_played: 10,
                ..Default::default()
            },
        );
        stats.games.insert(
            g2.id,
            GameStats {
                play_seconds: 500,
                last_played: 50,
                ..Default::default()
            },
        );
        let cfg = Config {
            library: Library {
                games: vec![g1.clone(), g2.clone(), g3.clone()],
                ..Default::default()
            },
            stats,
            ..Default::default()
        };

        let mut view = LibraryView::new(SortMode::MostPlayed);
        view.selected.insert(g1.id);
        view.selected.insert(g2.id);
        view.rebuild(&cfg);
        assert_eq!(view.map, vec![1, 0, 2]);
        assert_eq!(view.display_of(1), Some(0));

        view.filter.favorites = true;
        view.rebuild(&cfg);
        assert_eq!(view.map, vec![0]);
        assert!(view.selected.contains(&g1.id));
        assert!(!view.selected.contains(&g2.id));
    }
}
