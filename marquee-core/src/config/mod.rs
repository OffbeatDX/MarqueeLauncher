mod bindings;
mod io;
mod migrate;
mod paths;
mod saver;
mod schema;

pub use bindings::*;
pub use migrate::{migrate_and_save, needs_migration};
pub use paths::*;
pub use schema::*;

use io::PersistedFile;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use uuid::Uuid;

/// How many days of per-day playtime each game keeps.
pub const HISTORY_DAYS: i64 = 400;

impl io::PersistedFile for Settings {
    const FILE_NAME: &'static str = "settings.json";
    const CURRENT_VERSION: u32 = 1;
    const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>] = &[];
}
impl io::PersistedFile for Library {
    const FILE_NAME: &'static str = "library.json";
    const CURRENT_VERSION: u32 = 1;
    const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>] = &[];
}
impl io::PersistedFile for Stats {
    const FILE_NAME: &'static str = "stats.json";
    const CURRENT_VERSION: u32 = 1;
    const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>] = &[];
}

#[derive(Debug, Clone, Default)]
pub struct KnownGood {
    pub settings: bool,
    pub library: bool,
    pub stats: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub settings: Settings,
    pub library: Library,
    pub stats: Stats,
    pub known_good: KnownGood,
    /// True only on a genuine fresh install (no settings/library existed on disk and
    /// no legacy games.json to import). Drives the first-run onboarding wizard; not
    /// persisted, so it resets to false once any config has been written.
    pub first_run: bool,
    /// One line per config file that was on disk but couldn't be used, so
    /// defaults were loaded in its place (see `io::LoadProblem`). Shown once at
    /// startup; not persisted.
    pub load_problems: Vec<String>,
}

pub fn report_save(label: &str, result: Result<(), String>) {
    if let Err(e) = result {
        log::error!("failed to save {label}: {e}");
    }
}

impl ServerProfile {
    /// Connection fields required when saving or assigning this profile.
    /// A blank keychip preserves the value already in segatools.ini.
    pub fn validate_connection(&self) -> Result<(), &'static str> {
        if crate::segatools::host_of(&self.url).is_empty() {
            return Err("Enter a server address with a host name or IP address.");
        }
        if self.segatools {
            if self.keychip.chars().any(char::is_control) {
                return Err("Remove control characters from the keychip.");
            }
        } else if self.pcbid.trim().is_empty() || self.pcbid.chars().any(char::is_control) {
            return Err("Enter a valid PCBID for the spice2x server.");
        }
        Ok(())
    }
}

impl Config {
    pub fn save_settings(&mut self) -> Result<(), String> {
        io::save_file(&self.settings, &mut self.known_good.settings)
    }
    pub fn save_library(&mut self) -> Result<(), String> {
        io::save_file(&self.library, &mut self.known_good.library)
    }
    pub fn save_stats(&mut self) -> Result<(), String> {
        io::save_file(&self.stats, &mut self.known_good.stats)
    }

    // Runtime saves are debounced and written on a background thread. Serialization
    // still happens here on the UI thread (cheap); the blocking fsync + rename is
    // what moves off the event loop. `flush_saves()` forces these out on quit/launch.
    pub fn queue_settings(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.settings).map_err(|e| e.to_string())?;
        saver::queue(config_dir().join(Settings::FILE_NAME), bytes);
        Ok(())
    }
    pub fn queue_library(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.library).map_err(|e| e.to_string())?;
        saver::queue(config_dir().join(Library::FILE_NAME), bytes);
        Ok(())
    }
    pub fn queue_stats(&self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.stats).map_err(|e| e.to_string())?;
        saver::queue(config_dir().join(Stats::FILE_NAME), bytes);
        Ok(())
    }

    pub fn stats_of(&self, id: Uuid) -> GameStats {
        self.stats.games.get(&id).cloned().unwrap_or_default()
    }

    pub fn server_of(&self, id: Option<Uuid>) -> Option<&ServerProfile> {
        let id = id?;
        self.library.servers.iter().find(|s| s.id == id)
    }

    pub fn record_launch(&mut self, id: Uuid) -> Result<(), String> {
        let s = self.stats.games.entry(id).or_default();
        s.launch_count = s.launch_count.saturating_add(1);
        s.last_played = now_unix();
        self.queue_stats()
    }

    pub fn record_playtime(&mut self, id: Uuid, secs: u64) -> Result<(), String> {
        if secs == 0 {
            return Ok(());
        }
        let s = self.stats.games.entry(id).or_default();
        s.play_seconds = s.play_seconds.saturating_add(secs);
        s.last_session = secs;
        s.longest_session = s.longest_session.max(secs);
        let end = now_unix();
        add_play_days(
            &mut s.days,
            end.saturating_sub(secs),
            end,
            crate::clock::local_offset,
        );
        self.queue_stats()
    }

    /// An activity heatmap: `weeks` columns of seven days (Monday first), the
    /// last column holding today, each cell a level from 0 (no play) to 4
    /// (two hours or more); days after today are -1. One game's history, or
    /// the whole library's summed when `id` is None.
    pub fn heat(&self, id: Option<Uuid>, weeks: usize) -> Vec<i32> {
        let mut per_day: BTreeMap<i64, u64> = BTreeMap::new();
        let games = self
            .stats
            .games
            .iter()
            .filter(|(gid, _)| id.is_none_or(|want| **gid == want));
        for (_, s) in games {
            for (k, secs) in &s.days {
                if let Some(day) = crate::clock::parse_day_key(k) {
                    let e = per_day.entry(day).or_default();
                    *e = e.saturating_add(*secs);
                }
            }
        }
        heat_grid(&per_day, crate::clock::local_day(now_unix()), weeks)
    }

    /// Days in a row with any play, across the library, ending today (or
    /// yesterday, so a streak isn't lost before today's session).
    pub fn streak(&self) -> u32 {
        let played: HashSet<i64> = self
            .stats
            .games
            .values()
            .flat_map(|s| s.days.iter())
            .filter(|(_, secs)| **secs > 0)
            .filter_map(|(k, _)| crate::clock::parse_day_key(k))
            .collect();
        streak_ending(&played, crate::clock::local_day(now_unix()))
    }
}

fn streak_ending(played: &HashSet<i64>, today: i64) -> u32 {
    let mut day = if played.contains(&today) {
        today
    } else {
        today - 1
    };
    let mut n = 0;
    while played.contains(&day) {
        n += 1;
        day -= 1;
    }
    n
}

/// Spread a session from `start` to `end` (unix seconds) over the local days
/// it touched, splitting at local midnight, then drop days older than
/// `HISTORY_DAYS`. `offset` gives the local clock's lead over UTC at a moment
/// (clock::local_offset; a parameter so tests can fix the time zone).
fn add_play_days(
    days: &mut BTreeMap<String, u64>,
    start: u64,
    end: u64,
    offset: impl Fn(u64) -> i64,
) {
    let (mut t, end) = (start as i64, end as i64);
    while t < end {
        let off = offset(t as u64);
        let day = (t + off).div_euclid(86_400);
        let midnight = (day + 1) * 86_400 - off;
        let stop = midnight.min(end);
        *days.entry(crate::clock::day_key(day)).or_default() += (stop - t) as u64;
        t = stop;
    }
    let today = (end + offset(end.max(0) as u64)).div_euclid(86_400);
    let oldest = crate::clock::day_key(today - HISTORY_DAYS + 1);
    // "YYYY-MM-DD" keys sort chronologically.
    days.retain(|k, _| k.as_str() >= oldest.as_str());
}

/// Lay per-day seconds out as `heat` describes.
fn heat_grid(per_day: &BTreeMap<i64, u64>, today: i64, weeks: usize) -> Vec<i32> {
    let first = today - crate::clock::weekday_mon0(today) - 7 * (weeks as i64 - 1);
    (0..weeks as i64 * 7)
        .map(|i| {
            let day = first + i;
            if day > today {
                return -1;
            }
            match per_day.get(&day).copied().unwrap_or(0) {
                0 => 0,
                s if s < 1800 => 1,
                s if s < 3600 => 2,
                s if s < 7200 => 3,
                _ => 4,
            }
        })
        .collect()
}

/// Give games that have stats but no per-day history (stats from before it
/// was kept, or saved by an older build) one day: their last session, on the
/// day it was played. In memory only; it reaches disk with the next stats save.
fn seed_play_days(stats: &mut Stats) {
    for s in stats.games.values_mut() {
        if s.days.is_empty() && s.last_played > 0 && s.last_session > 0 {
            let day = crate::clock::local_day(s.last_played);
            s.days.insert(crate::clock::day_key(day), s.last_session);
        }
    }
}

/// Force all pending debounced config writes to disk synchronously. Called on quit
/// and before launching a game so a hard power-cut can't lose committed edits.
pub fn flush_saves() {
    let _ = saver::flush_checked();
}

/// [`flush_saves`], returning any per-file errors so exit/reload can warn before proceeding.
pub fn flush_saves_checked() -> Result<(), Vec<String>> {
    saver::flush_checked()
}

/// Flush pending saves and re-read config from disk.
pub fn reload() -> Result<Config, String> {
    if let Err(errors) = flush_saves_checked() {
        return Err(errors.join("\n"));
    }
    Ok(load())
}

/// Background saves that failed since the last call (see `saver`): the UI
/// polls this and shows them, since the save itself was queued fine.
pub fn take_save_failures() -> Vec<String> {
    saver::take_failures()
}

pub fn load() -> Config {
    load_from(&config_dir())
}

/// `load` against an explicit directory, so tests can give it a fresh one of
/// their own instead of sharing the process-wide `config_dir()`.
fn load_from(dir: &Path) -> Config {
    let mut cfg = Config::default();
    let (settings, settings_problem) = io::load_in::<Settings>(dir, &mut cfg.known_good.settings);
    let (library, library_problem) = io::load_in::<Library>(dir, &mut cfg.known_good.library);
    let (stats, stats_problem) = io::load_in::<Stats>(dir, &mut cfg.known_good.stats);
    cfg.settings = settings;
    cfg.library = library;
    cfg.stats = stats;
    // Capture the fresh-install signal before fixups/baseline writes flip the flags.
    let fresh = !cfg.known_good.settings
        && !cfg.known_good.library
        && settings_problem.is_none()
        && library_problem.is_none();
    cfg.load_problems = [settings_problem, library_problem, stats_problem]
        .iter()
        .flatten()
        .map(io::LoadProblem::message)
        .collect();

    seed_play_days(&mut cfg.stats);
    let (fixed_library, fixed_stats) = fixup_ids(&mut cfg);
    if fixed_library {
        report_save(
            "library",
            io::save_in(dir, &cfg.library, &mut cfg.known_good.library),
        );
    }
    if fixed_stats {
        report_save(
            "stats",
            io::save_in(dir, &cfg.stats, &mut cfg.known_good.stats),
        );
    }

    let pending_legacy = migrate::needs_migration_in(dir);
    // Legacy games.json users are importing an existing library, not first-running.
    cfg.first_run = fresh && !pending_legacy;
    if !pending_legacy {
        if !cfg.known_good.settings && !io::is_protected(&dir.join(Settings::FILE_NAME)) {
            report_save(
                "settings",
                io::save_in(dir, &cfg.settings, &mut cfg.known_good.settings),
            );
        }
        if !cfg.known_good.library && !io::is_protected(&dir.join(Library::FILE_NAME)) {
            report_save(
                "library",
                io::save_in(dir, &cfg.library, &mut cfg.known_good.library),
            );
        }
        if !cfg.known_good.stats && !io::is_protected(&dir.join(Stats::FILE_NAME)) {
            report_save(
                "stats",
                io::save_in(dir, &cfg.stats, &mut cfg.known_good.stats),
            );
        }
    } else {
        log::info!(
            "legacy games.json found at {} — skipping baseline write until migration",
            dir.join("games.json").display()
        );
    }
    validate_settings(&mut cfg.settings);
    cfg
}

/// Repair id/reference invariants in-memory and report which files changed.
/// Persistence is the caller's job (see `load`) so this stays pure and unit-testable
/// without ever touching `config_dir()`.
fn fixup_ids(cfg: &mut Config) -> (bool, bool) {
    let mut touched_library = false;
    let mut touched_stats = false;

    let mut seen: HashSet<Uuid> = HashSet::new();
    for s in &mut cfg.library.servers {
        if s.id.is_nil() || !seen.insert(s.id) {
            s.id = Uuid::new_v4();
            seen.insert(s.id);
            touched_library = true;
        }
    }
    let valid_servers: HashSet<Uuid> = cfg.library.servers.iter().map(|s| s.id).collect();

    let mut seen: HashSet<Uuid> = HashSet::new();
    for g in &mut cfg.library.games {
        if g.id.is_nil() || !seen.insert(g.id) {
            g.id = Uuid::new_v4();
            seen.insert(g.id);
            touched_library = true;
        }
        if g.server_id.is_some_and(|sid| !valid_servers.contains(&sid)) {
            g.server_id = None;
            touched_library = true;
        }
    }

    // Stats for games no longer in the library are dropped, but only against a
    // library that was really read from disk and has games in it. One that
    // failed to load is replaced by an empty default, and pruning against that
    // would erase every play record over what may be a single bad character in
    // library.json. The empty library written in its place loads fine on the
    // next start, so an empty library keeps the stats too: they are still
    // there when the user puts the set-aside file back.
    if cfg.known_good.library && !cfg.library.games.is_empty() {
        let game_ids: HashSet<Uuid> = cfg.library.games.iter().map(|g| g.id).collect();
        let before = cfg.stats.games.len();
        cfg.stats.games.retain(|id, _| game_ids.contains(id));
        if cfg.stats.games.len() != before {
            touched_stats = true;
        }
    }

    (touched_library, touched_stats)
}

/// One-time hand-off of the ASIO settings out of `settings.json` and into the
/// shared `asio-settings.json`, which the standalone tray app reads too. The
/// local fields are reset to their defaults on the way out, so they drop out of
/// `settings.json` on the next save (each skips serializing at its default).
///
/// Returns whether `settings.json` needs saving.
///
/// Seeds **field by field, and only where the shared file is still at its
/// default**, rather than all-or-nothing on whether the file exists. The
/// tray app may have run first and written a value or two, and skipping the
/// whole migration because of that would silently drop the user's driver,
/// buffer and mirror choices; overwriting wholesale would undo whatever they
/// had just set in the tray. Filling the gaps is right whichever app ran first.
///
/// It stays a one-shot without needing a flag, because the fields it reads are
/// cleared on the way out — a second run finds nothing to carry.
pub fn migrate_asio_settings(s: &mut Settings, asio: &marquee_asio_shared::SharedSettings) -> bool {
    let d = Settings::default();
    let carried = s.asio_downstream_driver != d.asio_downstream_driver
        || s.asio_buffer_frames != d.asio_buffer_frames
        || s.asio_mirror_enabled != d.asio_mirror_enabled
        || s.asio_mirror_device != d.asio_mirror_device
        || s.asio_output_volume != d.asio_output_volume
        || s.asio_loopback_volume != d.asio_loopback_volume;
    if !carried {
        return false;
    }

    log::info!("asio: seeding asio-settings.json from settings.json");
    let blank = marquee_asio_shared::AsioSettings::default();
    asio.set(|a| {
        if a.output_asio_driver == blank.output_asio_driver {
            a.output_asio_driver = s.asio_downstream_driver.clone();
        }
        if a.buffer_frames == blank.buffer_frames {
            a.buffer_frames = s.asio_buffer_frames;
        }
        if a.mirror_device_id == blank.mirror_device_id {
            a.mirror_enabled = s.asio_mirror_enabled;
            a.mirror_device_id = s.asio_mirror_device.clone();
        }
        if a.output_volume == blank.output_volume {
            a.output_volume = s.asio_output_volume;
        }
        if a.loopback_volume == blank.loopback_volume {
            a.loopback_volume = s.asio_loopback_volume;
        }
        if a.log_level == blank.log_level {
            a.log_level = s.log_level.clone();
        }
    });
    // Durably, before the fields that fed it are cleared below.
    if let Err(e) = asio.flush_checked() {
        log::warn!("asio: couldn't flush migrated settings ({e}); keeping legacy fields");
        return false;
    }

    s.asio_downstream_driver = d.asio_downstream_driver;
    s.asio_buffer_frames = d.asio_buffer_frames;
    s.asio_mirror_enabled = d.asio_mirror_enabled;
    s.asio_mirror_device = d.asio_mirror_device;
    s.asio_output_volume = d.asio_output_volume;
    s.asio_loopback_volume = d.asio_loopback_volume;
    true
}

fn validate_settings(s: &mut Settings) {
    if !THEMES.contains(&s.theme.as_str()) {
        log::warn!(
            "settings: unknown theme {:?}; using {:?}",
            s.theme,
            Settings::default().theme
        );
        s.theme = Settings::default().theme;
    }
    if !SORT_MODES.contains(&s.sort_mode.as_str()) {
        log::warn!(
            "settings: unknown sort_mode {:?}; using {:?}",
            s.sort_mode,
            Settings::default().sort_mode
        );
        s.sort_mode = Settings::default().sort_mode;
    }
    if !s.marquee_tile_scale.is_finite()
        || s.marquee_tile_scale < MARQUEE_TILE_SCALE_MIN
        || s.marquee_tile_scale > MARQUEE_TILE_SCALE_MAX
    {
        let clamped = if s.marquee_tile_scale.is_finite() {
            s.marquee_tile_scale
                .clamp(MARQUEE_TILE_SCALE_MIN, MARQUEE_TILE_SCALE_MAX)
        } else {
            1.0
        };
        log::warn!(
            "settings: marquee_tile_scale {} out of range; using {clamped}",
            s.marquee_tile_scale
        );
        s.marquee_tile_scale = clamped;
    }
    const LEVELS: &[&str] = &["off", "error", "warn", "info", "debug", "trace"];
    let level = s.log_level.to_ascii_lowercase();
    if !LEVELS.contains(&level.as_str()) {
        log::warn!(
            "settings: unknown log_level {:?}; using {:?}",
            s.log_level,
            Settings::default().log_level
        );
        s.log_level = Settings::default().log_level;
    } else {
        s.log_level = level;
    }
}

fn now_unix() -> u64 {
    crate::clock::unix_secs()
}

#[cfg(test)]
mod tests {
    use super::io::PersistedFile;
    use super::*;
    use std::path::PathBuf;

    const UTC: fn(u64) -> i64 = |_| 0;

    fn day_unix(y: i64, m: u32, d: u32) -> u64 {
        (crate::clock::days_from_civil(y, m, d) * 86_400) as u64
    }

    #[test]
    fn play_days_split_at_local_midnight() {
        let mut days = BTreeMap::new();
        // 23:30 to 01:00 the next day.
        let start = day_unix(2026, 10, 15) + 23 * 3600 + 1800;
        add_play_days(&mut days, start, start + 5400, UTC);
        assert_eq!(days.get("2026-10-15"), Some(&1800));
        assert_eq!(days.get("2026-10-16"), Some(&3600));
    }

    #[test]
    fn play_days_follow_the_local_offset() {
        let mut days = BTreeMap::new();
        // 20:00 UTC is 05:00 the next day at UTC+9.
        let start = day_unix(2026, 10, 15) + 20 * 3600;
        add_play_days(&mut days, start, start + 600, |_| 9 * 3600);
        assert_eq!(days.keys().collect::<Vec<_>>(), ["2026-10-16"]);
    }

    #[test]
    fn play_days_drop_history_past_the_window() {
        let mut days = BTreeMap::new();
        days.insert("2020-01-01".to_string(), 100);
        let start = day_unix(2026, 10, 16) + 3600;
        add_play_days(&mut days, start, start + 60, UTC);
        assert!(!days.contains_key("2020-01-01"));
        assert_eq!(days.get("2026-10-16"), Some(&60));
    }

    #[test]
    fn heat_grid_ends_on_today_with_levels() {
        let today = crate::clock::days_from_civil(2026, 10, 16); // a Friday
        let mut per_day = BTreeMap::new();
        per_day.insert(today, 7200); // 2h -> 4
        per_day.insert(today - 1, 600); // 10m -> 1
        per_day.insert(today - 7, 2400); // 40m -> 2
        let g = heat_grid(&per_day, today, 2);
        assert_eq!(g.len(), 14);
        // Friday is index 4 of the last column; Saturday and Sunday are future.
        assert_eq!(&g[7..], &[0, 0, 0, 1, 4, -1, -1]);
        assert_eq!(g[4], 2);
    }

    #[test]
    fn streak_counts_back_from_today_or_yesterday() {
        let played: HashSet<i64> = [10, 9, 8, 5].into_iter().collect();
        assert_eq!(streak_ending(&played, 10), 3);
        assert_eq!(streak_ending(&played, 11), 3); // nothing yet today
        assert_eq!(streak_ending(&played, 12), 0);
    }

    #[test]
    fn seeding_gives_old_stats_their_last_session() {
        let mut stats = Stats::default();
        let id = Uuid::new_v4();
        stats.games.insert(
            id,
            GameStats {
                last_played: day_unix(2026, 10, 14) + 12 * 3600,
                last_session: 900,
                ..Default::default()
            },
        );
        seed_play_days(&mut stats);
        assert_eq!(stats.games[&id].days.values().sum::<u64>(), 900);
    }

    #[test]
    fn stats_without_history_still_load() {
        let s: GameStats = serde_json::from_str(r#"{"launch_count":3}"#).unwrap();
        assert!(s.days.is_empty());
        let back = serde_json::to_string(&s).unwrap();
        assert!(!back.contains("days"));
    }

    /// A settings.json written before volume existed must come back at full
    /// volume. Serde's numeric default is 0, which would silently mute every
    /// existing user on upgrade.
    #[test]
    fn missing_volume_fields_default_to_full() {
        let s: Settings = serde_json::from_str(r#"{ "theme": "Dark" }"#).unwrap();
        assert_eq!(s.asio_output_volume, 100);
        assert_eq!(s.asio_loopback_volume, 100);
    }

    fn legacy_asio_settings() -> Settings {
        Settings {
            asio_downstream_driver: "Focusrite USB ASIO".into(),
            asio_buffer_frames: 256,
            asio_mirror_enabled: true,
            asio_mirror_device: "cable-in".into(),
            asio_output_volume: 80,
            asio_loopback_volume: 60,
            log_level: "debug".into(),
            ..Default::default()
        }
    }

    fn temp_shared(tag: &str) -> (marquee_asio_shared::SharedSettings, PathBuf) {
        let p =
            std::env::temp_dir().join(format!("marquee-migrate-{}-{tag}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        (marquee_asio_shared::SharedSettings::load_from(p.clone()), p)
    }

    #[test]
    fn asio_migration_carries_values_across_and_clears_the_originals() {
        let (asio, path) = temp_shared("carry");
        let mut s = legacy_asio_settings();
        assert!(migrate_asio_settings(&mut s, &asio));

        let a = asio.get();
        assert_eq!(a.output_asio_driver, "Focusrite USB ASIO");
        assert_eq!(a.buffer_frames, 256);
        assert!(a.mirror_enabled);
        assert_eq!(a.mirror_device_id, "cable-in");
        assert_eq!(a.output_volume, 80);
        assert_eq!(a.loopback_volume, 60);
        assert_eq!(a.log_level, "debug");

        // Cleared, so they drop out of settings.json on the next save and the
        // migration can't run twice off a stale copy.
        let d = Settings::default();
        assert_eq!(s.asio_downstream_driver, d.asio_downstream_driver);
        assert_eq!(s.asio_buffer_frames, d.asio_buffer_frames);
        assert_eq!(s.asio_mirror_enabled, d.asio_mirror_enabled);
        assert_eq!(s.asio_mirror_device, d.asio_mirror_device);
        assert_eq!(s.asio_output_volume, d.asio_output_volume);
        assert_eq!(s.asio_loopback_volume, d.asio_loopback_volume);

        // ...and it's a no-op the second time round.
        assert!(!migrate_asio_settings(&mut s, &asio));

        drop(asio);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn asio_migration_fills_gaps_without_clobbering_the_tray() {
        // The tray app ran first and the user moved a fader. Migrating must not
        // overwrite that, and must not skip the fields the tray never set —
        // doing either loses settings the user chose.
        let (asio, path) = temp_shared("existing");
        asio.set(|a| a.output_volume = 25);
        asio.flush();

        let mut s = legacy_asio_settings();
        assert!(migrate_asio_settings(&mut s, &asio));

        let a = asio.get();
        assert_eq!(a.output_volume, 25, "the tray's value must survive");
        assert_eq!(
            a.output_asio_driver, "Focusrite USB ASIO",
            "the gap must be filled"
        );
        assert_eq!(a.buffer_frames, 256);
        assert_eq!(a.mirror_device_id, "cable-in");
        assert_eq!(a.loopback_volume, 60);
        assert_eq!(s.asio_output_volume, Settings::default().asio_output_volume);

        drop(asio);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn asio_migration_skips_a_settings_file_with_nothing_to_carry() {
        let (asio, path) = temp_shared("nothing");
        let mut s = Settings::default();
        assert!(!migrate_asio_settings(&mut s, &asio));
        drop(asio);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn migrated_asio_fields_stop_being_serialized() {
        // The whole point of clearing them: they leave settings.json for good.
        let json = serde_json::to_string(&Settings::default()).unwrap();
        for key in [
            "asio_downstream_driver",
            "asio_buffer_frames",
            "asio_mirror_enabled",
            "asio_mirror_device",
            "asio_output_volume",
            "asio_loopback_volume",
        ] {
            assert!(!json.contains(key), "{key} should not be written any more");
        }
    }

    #[test]
    fn validate_settings_clamps_unknown_enums() {
        let mut s = Settings {
            theme: "Neon".into(),
            sort_mode: "bogus".into(),
            log_level: "VERBOSE".into(),
            ..Settings::default()
        };
        validate_settings(&mut s);
        assert_eq!(s.theme, "Dark");
        assert_eq!(s.sort_mode, "manual");
        assert_eq!(s.log_level, "info");
    }

    #[test]
    fn full_config_load_round_trip() {
        let dir = temp_dir("full_load");
        let settings_path = dir.join(Settings::FILE_NAME);
        let library_path = dir.join(Library::FILE_NAME);
        let stats_path = dir.join(Stats::FILE_NAME);

        let sid = Uuid::new_v4();
        let gid = Uuid::new_v4();
        let mut kg = false;
        io::save_path(
            &settings_path,
            &Settings {
                theme: "Light".into(),
                ..Settings::default()
            },
            &mut kg,
        )
        .unwrap();
        io::save_path(
            &library_path,
            &Library {
                version: 1,
                servers: vec![ServerProfile {
                    id: sid,
                    name: "S".into(),
                    ..Default::default()
                }],
                games: vec![GameEntry {
                    id: gid,
                    name: "G".into(),
                    server_id: Some(sid),
                    ..Default::default()
                }],
            },
            &mut kg,
        )
        .unwrap();
        io::save_path(
            &stats_path,
            &Stats {
                version: 1,
                games: [(
                    gid,
                    GameStats {
                        launch_count: 2,
                        ..Default::default()
                    },
                )]
                .into(),
            },
            &mut kg,
        )
        .unwrap();

        let mut s_kg = false;
        let mut l_kg = false;
        let mut t_kg = false;
        let settings = io::load_path::<Settings>(&settings_path, &mut s_kg);
        let library = io::load_path::<Library>(&library_path, &mut l_kg);
        let stats = io::load_path::<Stats>(&stats_path, &mut t_kg);
        assert!(s_kg && l_kg && t_kg);
        assert_eq!(settings.theme, "Light");
        assert_eq!(library.games[0].id, gid);
        assert_eq!(stats.games.get(&gid).unwrap().launch_count, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn first_run_true_only_on_fresh_empty_dir() {
        // Its own empty dir, not config_dir(): under test that is one per-process
        // temp dir, shared with every other test and left behind afterwards, so a
        // later run that reuses the PID would find it already populated.
        let dir = temp_dir("first_run");
        // Empty → genuine fresh install.
        assert!(load_from(&dir).first_run);
        // load_from() wrote baseline settings/library, so a second load is no longer fresh.
        assert!(!load_from(&dir).first_run);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kb_defaults_apply_when_unset() {
        let cfg = Config::default();
        assert_eq!(kb_binding(&cfg, "nav-left"), "ArrowLeft");
        assert_eq!(kb_binding(&cfg, "launch"), "Enter");
        assert_eq!(kb_binding(&cfg, "no-such-action"), "");
    }

    #[test]
    fn kb_lookup_finds_action_by_combo() {
        let cfg = Config::default();
        assert_eq!(kb_lookup(&cfg, "Enter"), Some("launch"));
        assert_eq!(kb_lookup(&cfg, "ArrowLeft"), Some("nav-left"));
        assert_eq!(kb_lookup(&cfg, "NoSuchCombo"), None);
        assert_eq!(kb_lookup(&cfg, ""), None);
    }

    #[test]
    fn set_kb_binding_steals_combo_from_conflict() {
        let mut cfg = Config::default();
        set_kb_binding(&mut cfg, "launch", "C");
        assert_eq!(kb_binding(&cfg, "launch"), "C");
        assert_eq!(kb_binding(&cfg, "config"), "");
        assert_eq!(kb_lookup(&cfg, "C"), Some("launch"));
    }

    #[test]
    fn a_new_default_never_steals_a_bound_key() {
        let mut cfg = Config::default();
        assert_eq!(kb_binding(&cfg, "nav-up"), "ArrowUp");
        assert!(kb_vertical(&cfg));
        // A settings file from before nav-up existed, with ↑ bound to launch.
        cfg.settings
            .bindings
            .keyboard
            .insert("launch".into(), "ArrowUp".into());
        assert_eq!(kb_binding(&cfg, "nav-up"), "");
        assert_eq!(kb_lookup(&cfg, "ArrowUp"), Some("launch"));
        assert!(!kb_vertical(&cfg));
        // Binding it explicitly takes the key over as usual.
        set_kb_binding(&mut cfg, "nav-up", "ArrowUp");
        assert_eq!(kb_lookup(&cfg, "ArrowUp"), Some("nav-up"));
        assert_eq!(kb_binding(&cfg, "launch"), "");
    }

    #[test]
    fn set_kb_binding_empty_unbinds() {
        let mut cfg = Config::default();
        set_kb_binding(&mut cfg, "launch", "");
        assert_eq!(kb_binding(&cfg, "launch"), "");
        assert_eq!(kb_lookup(&cfg, "Enter"), None);
    }

    #[test]
    fn pad_add_bind_steal_and_remove() {
        let mut cfg = Config::default();
        assert!(!pad_exists(&cfg, "id1"));
        add_pad(&mut cfg, "id1", "Yuan");
        assert!(pad_exists(&cfg, "id1"));
        assert_eq!(pad_name(&cfg, "id1"), Some("Yuan".to_string()));
        assert_eq!(pad_list(&cfg).len(), 1);

        set_pad_binding(&mut cfg, "id1", "launch", "b3");
        assert_eq!(pad_binding(&cfg, "id1", "launch"), "b3");
        set_pad_binding(&mut cfg, "id1", "config", "b3");
        assert_eq!(pad_binding(&cfg, "id1", "config"), "b3");
        assert_eq!(pad_binding(&cfg, "id1", "launch"), "");

        remove_pad(&mut cfg, "id1");
        assert!(!pad_exists(&cfg, "id1"));
    }

    #[test]
    fn pad_bind_loses_names_the_essentials_a_change_would_unbind() {
        let mut cfg = Config::default();
        add_pad(&mut cfg, "id1", "Pad");
        // Half set up: nothing to lose yet, so anything goes.
        assert!(pad_bind_loses(&cfg, "id1", "launch", "").is_empty());
        for (a, i) in [
            ("nav-left", "a0-"),
            ("nav-right", "a0+"),
            ("launch", "b0"),
            ("back", "b1"),
        ] {
            set_pad_binding(&mut cfg, "id1", a, i);
        }
        // Clearing one, or stealing its input for another action.
        assert_eq!(pad_bind_loses(&cfg, "id1", "launch", ""), ["launch"]);
        assert_eq!(pad_bind_loses(&cfg, "id1", "favorite", "b1"), ["back"]);
        assert_eq!(pad_bind_loses(&cfg, "id1", "launch", "b1"), ["back"]);
        // Moving an essential to a fresh input, or rebinding it to the same
        // one, keeps everything.
        assert!(pad_bind_loses(&cfg, "id1", "launch", "b5").is_empty());
        assert!(pad_bind_loses(&cfg, "id1", "launch", "b0").is_empty());
        assert!(pad_bind_loses(&cfg, "id1", "favorite", "b5").is_empty());
        assert!(pad_bind_loses(&cfg, "id1", "favorite", "").is_empty());
        // Nothing to check on a pad that isn't there; and checking changes nothing.
        assert!(pad_bind_loses(&cfg, "nope", "launch", "").is_empty());
        assert_eq!(pad_binding(&cfg, "id1", "back"), "b1");
    }

    #[test]
    fn pad_relative_and_rename() {
        let mut cfg = Config::default();
        add_pad(&mut cfg, "id1", "Pad");
        set_pad_relative(&mut cfg, "id1", true);
        assert!(pad_list(&cfg)[0].relative);
        set_pad_name(&mut cfg, "id1", "Turntable");
        assert_eq!(pad_name(&cfg, "id1"), Some("Turntable".to_string()));
    }

    #[test]
    fn settings_round_trip_snake_case_and_versioned() {
        let mut s = Settings {
            theme: "Light".into(),
            sort_mode: "most-played".into(),
            clock_12h: true,
            keypad_right_phone: true,
            steam_libraries: vec!["D:/Steam".into()],
            ..Settings::default()
        };
        s.bindings.keyboard.insert("launch".into(), "X".into());
        s.bindings.controllers.push(ControllerProfile {
            id: "pad1".into(),
            name: "Yuan".into(),
            relative_axis: true,
            bindings: [("nav-left".to_string(), "a0-".to_string())]
                .into_iter()
                .collect(),
        });
        let text = serde_json::to_string_pretty(&s).unwrap();
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("\"sort_mode\": \"most-played\""));
        assert!(text.contains("\"keypad_right_phone\": true"));
        assert!(text.contains("\"relative_axis\": true"));
        assert!(!text.contains("sortMode"));
        assert!(!text.contains("relativeAxis"));

        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.theme, "Light");
        assert_eq!(back.sort_mode, "most-played");
        assert!(back.clock_12h && back.keypad_right_phone);
        assert_eq!(
            back.bindings.keyboard.get("launch").map(String::as_str),
            Some("X")
        );
        assert_eq!(
            back.bindings.controllers[0]
                .bindings
                .get("nav-left")
                .map(String::as_str),
            Some("a0-")
        );
    }

    #[test]
    fn library_round_trip_snake_case_and_versioned() {
        let sid = Uuid::new_v4();
        let lib = Library {
            version: 1,
            servers: vec![ServerProfile {
                id: sid,
                name: "Live".into(),
                url: "http://h/".into(),
                pcbid: "ABC".into(),
                segatools: false,
                keychip: String::new(),
            }],
            games: vec![GameEntry {
                id: Uuid::new_v4(),
                name: "IIDX".into(),
                server_id: Some(sid),
                folder: "C:/g".into(),
                screen_rotation: Some(90),
                ..GameEntry::default()
            }],
        };
        let text = serde_json::to_string_pretty(&lib).unwrap();
        assert!(text.contains("\"version\": 1"));
        assert!(text.contains("\"server_id\""));
        let back: Library = serde_json::from_str(&text).unwrap();
        assert_eq!(back.games[0].server_id, Some(sid));
        assert_eq!(back.games[0].screen_rotation, Some(90));
        assert!(!text.contains("launch_count"));
        assert!(!text.contains("play_seconds"));
    }

    #[test]
    fn stats_round_trip_keyed_by_uuid() {
        let id = Uuid::new_v4();
        let mut stats = Stats::default();
        stats.games.insert(
            id,
            GameStats {
                launch_count: 7,
                last_played: 1_700_000_000,
                play_seconds: 42_000,
                last_session: 3_600,
                longest_session: 9_000,
                ..Default::default()
            },
        );
        let text = serde_json::to_string_pretty(&stats).unwrap();
        assert!(text.contains("\"version\": 1"));
        let back: Stats = serde_json::from_str(&text).unwrap();
        assert_eq!(back.games.get(&id).unwrap().launch_count, 7);
        assert_eq!(back.games.get(&id).unwrap().longest_session, 9_000);
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "mq_cfg_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn atomic_overwrite_keeps_previous_as_bak_and_leaves_no_tmp() {
        let dir = temp_dir("atomic");
        let path = dir.join(Library::FILE_NAME);

        let mut kg = false;
        let mut lib = Library::default();
        lib.games.push(GameEntry {
            id: Uuid::new_v4(),
            name: "first".into(),
            ..GameEntry::default()
        });
        io::save_path(&path, &lib, &mut kg).unwrap();
        assert!(kg);
        assert!(path.exists());
        assert!(!path.with_extension("json.bak").exists());

        lib.games[0].name = "second".into();
        io::save_path(&path, &lib, &mut kg).unwrap();
        let bak = dir.join("library.json.bak");
        assert!(bak.exists(), ".bak should hold the previous contents");
        assert!(std::fs::read_to_string(&bak).unwrap().contains("first"));
        assert!(std::fs::read_to_string(&path).unwrap().contains("second"));

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "atomic write left a .tmp residue");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_recovery_renames_and_leaves_bak_untouched() {
        let dir = temp_dir("corrupt");
        let path = dir.join(Settings::FILE_NAME);
        std::fs::write(dir.join("settings.json.bak"), "{ \"version\": 1 }").unwrap();
        std::fs::write(&path, "{ this is not valid json ").unwrap();

        let mut kg = true;
        let loaded = io::load_path::<Settings>(&path, &mut kg);
        assert!(!kg, "a corrupt file is not known-good");
        assert_eq!(loaded.theme, Settings::default().theme);
        assert!(
            dir.join("settings.json.corrupt.json").exists(),
            "corrupt file moved aside"
        );
        assert!(!path.exists(), "rename (not copy) removes the original");
        assert!(dir.join("settings.json.bak").exists(), ".bak left intact");
        assert!(std::fs::read_to_string(dir.join("settings.json.bak"))
            .unwrap()
            .contains("version"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn version_too_new_is_quarantined() {
        let dir = temp_dir("toonew");
        let path = dir.join(Settings::FILE_NAME);
        std::fs::write(&path, "{ \"version\": 99, \"theme\": \"Light\" }").unwrap();

        let mut kg = true;
        let loaded = io::load_path::<Settings>(&path, &mut kg);
        assert!(!kg);
        assert_eq!(loaded.theme, Settings::default().theme);
        assert!(dir.join("settings.json.v99.json").exists());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A file type at v2 whose v1→v2 migration fails, and one whose v2 bump
    /// has no migration registered at all.
    #[derive(serde::Serialize, serde::Deserialize, Default)]
    struct FailsToMigrate {
        version: u32,
    }
    impl io::PersistedFile for FailsToMigrate {
        const FILE_NAME: &'static str = "fails.json";
        const CURRENT_VERSION: u32 = 2;
        const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>] =
            &[|_| Err("boom".to_string())];
    }
    #[derive(serde::Serialize, serde::Deserialize, Default)]
    struct NoMigration {
        version: u32,
    }
    impl io::PersistedFile for NoMigration {
        const FILE_NAME: &'static str = "nomig.json";
        const CURRENT_VERSION: u32 = 2;
        const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>] = &[];
    }

    /// Loads `T` from a v1 file that can't be brought up to date, then saves
    /// defaults as `load_from`'s baseline write would: the user's file must
    /// survive, moved aside.
    fn unmigratable_file_survives<T: io::PersistedFile>(tag: &str) {
        let dir = temp_dir(tag);
        let path = dir.join(T::FILE_NAME);
        let original = "{ \"version\": 1, \"precious\": true }";
        std::fs::write(&path, original).unwrap();

        let mut kg = true;
        let loaded = io::load_path::<T>(&path, &mut kg);
        assert!(!kg, "an unmigrated file is not known-good");
        let aside = dir.join(format!("{}.v1.unmigrated.json", T::FILE_NAME));
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), original);
        assert!(!path.exists(), "moved, not copied");

        io::save_path(&path, &loaded, &mut kg).unwrap();
        assert_eq!(std::fs::read_to_string(&aside).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_migration_quarantines_instead_of_being_overwritten() {
        unmigratable_file_survives::<FailsToMigrate>("migfail");
    }

    #[test]
    fn missing_migration_quarantines_instead_of_being_overwritten() {
        unmigratable_file_survives::<NoMigration>("nomig");
    }

    #[test]
    fn unversioned_is_quarantined() {
        let dir = temp_dir("unver");
        let path = dir.join(Stats::FILE_NAME);
        std::fs::write(&path, "{ \"games\": {} }").unwrap();
        let mut kg = true;
        let _ = io::load_path::<Stats>(&path, &mut kg);
        assert!(!kg);
        assert!(dir.join("stats.json.unversioned.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json5_comments_and_trailing_commas_tolerated() {
        let dir = temp_dir("json5");
        let path = dir.join(Settings::FILE_NAME);
        std::fs::write(
            &path,
            "{\n  // kiosk hand-edit\n  \"version\": 1,\n  \"theme\": \"Light\",\n}\n",
        )
        .unwrap();
        let mut kg = false;
        let loaded = io::load_path::<Settings>(&path, &mut kg);
        assert!(kg);
        assert_eq!(loaded.theme, "Light");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn utf8_bom_is_tolerated() {
        let dir = temp_dir("bom");
        let path = dir.join(Settings::FILE_NAME);
        std::fs::write(
            &path,
            b"\xEF\xBB\xBF{ \"version\": 1, \"theme\": \"Light\" }",
        )
        .unwrap();
        let mut kg = false;
        let loaded = io::load_path::<Settings>(&path, &mut kg);
        assert!(kg);
        assert_eq!(loaded.theme, "Light");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreadable_file_is_left_alone_not_treated_as_fresh() {
        // A directory where the file should be: exists, but read() fails with
        // something other than NotFound. Leave it untouched and refuse writes.
        let dir = temp_dir("unreadable");
        let path = dir.join(Settings::FILE_NAME);
        std::fs::create_dir_all(&path).unwrap();
        let mut kg = true;
        let loaded = io::load_path::<Settings>(&path, &mut kg);
        assert!(!kg);
        assert!(path.is_dir());
        assert!(io::save_path(&path, &loaded, &mut kg).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
    struct MigDemo {
        version: u32,
        #[serde(default)]
        n: i64,
    }
    fn mig_1_to_2(v: &mut Value) -> Result<(), String> {
        if let Some(s) = v.get("n").and_then(Value::as_str) {
            let parsed: i64 = s.parse().map_err(|_| "bad n".to_string())?;
            v.as_object_mut()
                .unwrap()
                .insert("n".into(), Value::from(parsed));
        }
        Ok(())
    }
    impl io::PersistedFile for MigDemo {
        const FILE_NAME: &'static str = "migdemo.json";
        const CURRENT_VERSION: u32 = 2;
        const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>] = &[mig_1_to_2];
    }

    #[test]
    fn migration_steps_v1_to_current() {
        let dir = temp_dir("mig");
        let path = dir.join(MigDemo::FILE_NAME);
        std::fs::write(&path, "{ \"version\": 1, \"n\": \"41\" }").unwrap();
        let mut kg = false;
        let loaded = io::load_path::<MigDemo>(&path, &mut kg);
        assert!(kg, "a migrated file is known-good");
        assert_eq!(loaded.n, 41);
        assert_eq!(loaded.version, 2);
        io::save_path(&path, &loaded, &mut kg).unwrap();
        assert!(std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"version\": 2"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A library and the stats of one of its games, written to `dir` the way
    /// the app saves them. Returns the game's id.
    fn write_library_with_stats(dir: &Path) -> Uuid {
        let id = Uuid::new_v4();
        let library = Library {
            version: Library::CURRENT_VERSION,
            games: vec![GameEntry {
                id,
                name: "a".into(),
                ..GameEntry::default()
            }],
            ..Default::default()
        };
        let mut stats = Stats::default();
        stats.games.insert(
            id,
            GameStats {
                launch_count: 12,
                play_seconds: 3_600,
                ..Default::default()
            },
        );
        io::save_in(dir, &library, &mut false).unwrap();
        io::save_in(dir, &stats, &mut false).unwrap();
        id
    }

    #[test]
    fn unloadable_library_keeps_the_stats_and_is_reported() {
        let dir = temp_dir("lib_bad");
        let id = write_library_with_stats(&dir);
        let good_library = std::fs::read_to_string(dir.join(Library::FILE_NAME)).unwrap();
        // One stray character: the kind of damage a hand edit leaves.
        std::fs::write(dir.join(Library::FILE_NAME), format!("{good_library}}}")).unwrap();

        let cfg = load_from(&dir);
        assert!(cfg.library.games.is_empty(), "defaults stand in");
        assert_eq!(
            cfg.stats.games.get(&id).map(|s| s.launch_count),
            Some(12),
            "the play record survives in memory"
        );
        let on_disk: Stats =
            serde_json::from_str(&std::fs::read_to_string(dir.join(Stats::FILE_NAME)).unwrap())
                .unwrap();
        assert_eq!(on_disk.games.get(&id).map(|s| s.play_seconds), Some(3_600));
        assert_eq!(cfg.load_problems.len(), 1, "{:?}", cfg.load_problems);
        assert!(cfg.load_problems[0].contains("library.json.corrupt.json"));

        // The next start reads the empty library written in its place, and
        // that one is good: the stats have to survive it as well.
        let again = load_from(&dir);
        assert!(again.load_problems.is_empty());
        assert!(again.known_good.library && again.library.games.is_empty());
        assert_eq!(again.stats.games.get(&id).map(|s| s.launch_count), Some(12));

        // Putting the set-aside file back, repaired, brings both back together.
        std::fs::write(dir.join(Library::FILE_NAME), good_library).unwrap();
        let restored = load_from(&dir);
        assert_eq!(restored.library.games.len(), 1);
        assert_eq!(
            restored.stats.games.get(&id).map(|s| s.launch_count),
            Some(12)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stats_of_a_removed_game_are_still_pruned() {
        let dir = temp_dir("lib_prune");
        let kept = write_library_with_stats(&dir);
        let gone = Uuid::new_v4();
        let mut stats: Stats =
            serde_json::from_str(&std::fs::read_to_string(dir.join(Stats::FILE_NAME)).unwrap())
                .unwrap();
        stats.games.insert(gone, GameStats::default());
        io::save_in(&dir, &stats, &mut false).unwrap();

        let cfg = load_from(&dir);
        assert!(cfg.load_problems.is_empty());
        assert!(cfg.stats.games.contains_key(&kept));
        assert!(!cfg.stats.games.contains_key(&gone));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_that_cannot_be_set_aside_is_reported_as_such() {
        let problem = io::LoadProblem {
            file: "stats.json",
            kept_as: None,
        };
        assert!(problem.message().contains("stats.json"));
        assert!(!problem.message().contains("kept it as"));
    }

    #[test]
    fn fixup_repairs_ids_dangling_refs_and_orphan_stats() {
        let good_server = Uuid::new_v4();
        let dangling = Uuid::new_v4();
        let dup = Uuid::new_v4();
        let orphan = Uuid::new_v4();

        let mut cfg = Config {
            library: Library {
                version: 1,
                servers: vec![ServerProfile {
                    id: good_server,
                    name: "S".into(),
                    ..Default::default()
                }],
                games: vec![
                    GameEntry {
                        id: Uuid::nil(),
                        name: "a".into(),
                        ..GameEntry::default()
                    },
                    GameEntry {
                        id: dup,
                        name: "b".into(),
                        server_id: Some(dangling),
                        ..GameEntry::default()
                    },
                    GameEntry {
                        id: dup,
                        name: "c".into(),
                        server_id: Some(good_server),
                        ..GameEntry::default()
                    },
                ],
            },
            ..Default::default()
        };
        // As after a load that read library.json from disk: orphan stats are
        // only pruned against a library that was.
        cfg.known_good.library = true;
        cfg.stats.games.insert(
            orphan,
            GameStats {
                launch_count: 5,
                ..Default::default()
            },
        );

        let (fixed_library, fixed_stats) = fixup_ids(&mut cfg);
        assert!(fixed_library, "library repairs reported");
        assert!(fixed_stats, "orphan-stat pruning reported");

        assert!(!cfg.library.games[0].id.is_nil(), "nil id repaired");
        assert!(
            cfg.library.games[1].server_id.is_none(),
            "dangling server_id cleared"
        );
        assert_ne!(
            cfg.library.games[1].id, cfg.library.games[2].id,
            "duplicate ids split"
        );
        assert_eq!(
            cfg.library.games[2].server_id,
            Some(good_server),
            "valid ref preserved"
        );
        assert!(cfg.stats.games.is_empty(), "orphan stat pruned");
    }

    #[test]
    fn stats_record_edit_preserves_delete_removes() {
        let id = Uuid::new_v4();
        let mut cfg = Config::default();
        cfg.stats.games.entry(id).or_default().launch_count = 2;
        cfg.stats.games.get_mut(&id).unwrap().play_seconds = 1000;

        assert_eq!(cfg.stats_of(id).launch_count, 2);
        assert_eq!(cfg.stats_of(id).play_seconds, 1000);

        cfg.stats.games.remove(&id);
        assert_eq!(cfg.stats_of(id), GameStats::default());
    }

    #[test]
    fn server_of_resolves_by_id() {
        let sid = Uuid::new_v4();
        let cfg = Config {
            library: Library {
                servers: vec![ServerProfile {
                    id: sid,
                    name: "Live".into(),
                    url: "u".into(),
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            cfg.server_of(Some(sid)).map(|s| s.name.as_str()),
            Some("Live")
        );
        assert!(cfg.server_of(Some(Uuid::new_v4())).is_none());
        assert!(cfg.server_of(None).is_none());
    }

    #[test]
    fn oversized_u64_version_quarantined_without_truncation() {
        let dir = std::env::temp_dir().join(format!("mq_ver_trunc_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for bad_ver in [4_294_967_296u64, 4_294_967_297u64] {
            let p = dir.join("settings.json");
            std::fs::write(&p, format!(r#"{{"version": {bad_ver}, "theme": "Light"}}"#)).unwrap();
            let mut good = false;
            let loaded: Settings = io::load_path(&p, &mut good);
            assert!(!good);
            assert_eq!(loaded.version, Settings::default().version);
            assert_eq!(loaded.theme, Settings::default().theme);
            assert!(!p.exists(), "should quarantine v{bad_ver}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
