use super::io::PersistedFile;
use super::schema::*;
use super::{Config, KnownGood};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub fn legacy_games_json_path() -> PathBuf {
    super::config_dir().join("games.json")
}

pub fn needs_migration() -> bool {
    needs_migration_in(&super::config_dir())
}

pub(super) fn needs_migration_in(dir: &Path) -> bool {
    if !dir.join("games.json").is_file() {
        return false;
    }
    library_empty_or_missing(dir)
}

fn library_empty_or_missing(dir: &Path) -> bool {
    let path = dir.join(Library::FILE_NAME);
    if !path.exists() {
        return true;
    }
    match std::fs::read_to_string(&path) {
        Ok(t) => serde_json::from_str::<Library>(t.trim_start_matches('\u{feff}'))
            .map(|lib| lib.games.is_empty() && lib.servers.is_empty())
            .unwrap_or(false),
        Err(_) => false,
    }
}

pub fn migrate_from_path(path: &Path) -> Result<Config, String> {
    let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let old: Value = json5::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("parse games.json: {e}"))?;
    let old = old.as_object().ok_or("games.json root must be an object")?;

    let mut settings = build_settings(old);
    let (library, mut stats) = build_library_and_stats(old)?;
    super::validate_settings(&mut settings);
    super::seed_play_days(&mut stats);

    Ok(Config {
        settings,
        library,
        stats,
        known_good: KnownGood::default(),
        first_run: false,
        load_problems: Vec::new(),
    })
}

pub fn migrate_and_save() -> Result<Config, String> {
    let path = legacy_games_json_path();
    let mut cfg = migrate_from_path(&path)?;
    cfg.save_settings()?;
    cfg.save_library()?;
    cfg.save_stats()?;
    cfg.known_good = KnownGood {
        settings: true,
        library: true,
        stats: true,
    };
    let backup = path.with_extension("json.migrated");
    std::fs::rename(&path, &backup).map_err(|e| format!("rename games.json: {e}"))?;
    log::info!(
        "migrated legacy config from {} -> split files (backup: {})",
        path.display(),
        backup.display()
    );
    Ok(cfg)
}

fn build_settings(old: &serde_json::Map<String, Value>) -> Settings {
    let bindings_old = old.get("bindings").and_then(Value::as_object);
    let keyboard: BTreeMap<String, String> = bindings_old
        .and_then(|b| b.get("keyboard"))
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();

    let controllers: Vec<ControllerProfile> = bindings_old
        .and_then(|b| b.get("controllers"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|c| {
                    let id = c.get("id").and_then(Value::as_str)?.to_string();
                    let name = c
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let relative_axis = c
                        .get("relativeAxis")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let binds: BTreeMap<String, String> = c
                        .get("bindings")
                        .and_then(Value::as_object)
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(ControllerProfile {
                        id,
                        name,
                        relative_axis,
                        bindings: binds,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Settings {
        version: 1,
        theme: str_field(old, "theme", "Dark"),
        // The legacy format had no interface-size setting: start on Auto.
        ui_zoom: 0,
        launcher_updates: false,
        fullscreen: bool_field(old, "fullscreen", true),
        update_before_launch: bool_field(old, "updateBeforeLaunch", true),
        include_pre_releases: bool_field(old, "includePreReleases", false),
        second_screen: bool_field(old, "secondScreen", true),
        second_screen_monitor: i32_field(old, "secondScreenMonitor", -1),
        second_screen_no_touch: bool_field(old, "secondScreenNoTouch", false),
        // Newer than the legacy format.
        touch_routing: false,
        force_stop_hotkey: str_field(old, "forceStopHotkey", "Ctrl+Shift+F12"),
        sort_mode: str_field(old, "sortMode", "manual"),
        attract: bool_field(old, "attract", false),
        attract_idle_secs: u32_field(old, "attractIdleSecs", 120),
        attract_step_secs: u32_field(old, "attractStepSecs", 8),
        attract_shuffle: bool_field(old, "attractShuffle", false),
        steam_libraries: old
            .get("steamLibraries")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
        log_level: str_field(old, "logLevel", "info"),
        clock_12h: bool_field(old, "clock12h", false),
        keypad_right_phone: bool_field(old, "keypadRightPhone", false),
        keypad_left_phone: bool_field(old, "keypadLeftPhone", false),
        keypad_right_random: bool_field(old, "keypadRightRandom", false),
        keypad_left_random: bool_field(old, "keypadLeftRandom", false),
        kiosk_pin: str_field(old, "kioskPin", ""),
        kiosk_unlock_secs: u32_field(old, "kioskUnlockSecs", 0),
        relaunch_on_crash: bool_field(old, "relaunchOnCrash", false),
        ui_sounds: Settings::default().ui_sounds,
        ui_sound_level: Settings::default().ui_sound_level,
        ignored_pads: Vec::new(),
        // The legacy games.json predates the Marquee ASIO driver; take defaults.
        asio_downstream_driver: Settings::default().asio_downstream_driver,
        asio_buffer_frames: Settings::default().asio_buffer_frames,
        asio_mirror_enabled: Settings::default().asio_mirror_enabled,
        asio_mirror_device: Settings::default().asio_mirror_device,
        asio_output_volume: Settings::default().asio_output_volume,
        asio_loopback_volume: Settings::default().asio_loopback_volume,
        marquee_tile_scale: Settings::default().marquee_tile_scale,
        bindings: Bindings {
            keyboard,
            controllers,
        },
    }
}

fn build_library_and_stats(
    old: &serde_json::Map<String, Value>,
) -> Result<(Library, Stats), String> {
    let mut servers_out = Vec::new();
    let mut name_to_id: BTreeMap<String, Uuid> = BTreeMap::new();

    if let Some(servers) = old.get("servers").and_then(Value::as_array) {
        for s in servers {
            let sid = Uuid::new_v4();
            let name = s
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            name_to_id.entry(name.clone()).or_insert(sid);
            servers_out.push(ServerProfile {
                id: sid,
                name,
                url: s
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                pcbid: s
                    .get("pcbid")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                segatools: s.get("segatools").and_then(Value::as_bool).unwrap_or(false),
                keychip: s
                    .get("keychip")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }

    let mut games_out = Vec::new();
    let mut stats_out: BTreeMap<Uuid, GameStats> = BTreeMap::new();

    if let Some(games) = old.get("games").and_then(Value::as_array) {
        for g in games {
            let gid = Uuid::new_v4();
            let server_name = g.get("server").and_then(Value::as_str);
            let server_id = server_name.and_then(|n| name_to_id.get(n).copied());

            let entry = GameEntry {
                id: gid,
                name: g
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                server_id,
                folder: g
                    .get("folder")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                exe: g
                    .get("exe")
                    .and_then(Value::as_str)
                    .unwrap_or("spice64.exe")
                    .to_string(),
                icon_path: g
                    .get("iconPath")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                banner: g.get("banner").and_then(Value::as_str).map(str::to_string),
                args: g
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                generic: g.get("generic").and_then(Value::as_bool).unwrap_or(false),
                segatools: g.get("segatools").and_then(Value::as_bool).unwrap_or(false),
                track_image: g
                    .get("trackImage")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                steam_appid: u32_field_obj(g, "steamAppid", 0),
                auto_update: g.get("autoUpdate").and_then(Value::as_bool).unwrap_or(true),
                screen_rotation: g
                    .get("screenRotation")
                    .and_then(Value::as_i64)
                    .map(|n| n as i32),
                favorite: g.get("favorite").and_then(Value::as_bool).unwrap_or(false),
                touch_main: false,
            };
            games_out.push(entry);

            let stat = GameStats {
                launch_count: u32_field_obj(g, "launchCount", 0),
                last_played: u64_field_obj(g, "lastPlayed", 0),
                play_seconds: u64_field_obj(g, "playSeconds", 0),
                last_session: u64_field_obj(g, "lastSession", 0),
                longest_session: u64_field_obj(g, "longestSession", 0),
                ..Default::default()
            };
            if stat.launch_count > 0
                || stat.last_played > 0
                || stat.play_seconds > 0
                || stat.last_session > 0
                || stat.longest_session > 0
            {
                stats_out.insert(gid, stat);
            }
        }
    }

    Ok((
        Library {
            version: 1,
            servers: servers_out,
            games: games_out,
        },
        Stats {
            version: 1,
            games: stats_out,
        },
    ))
}

fn str_field(old: &serde_json::Map<String, Value>, key: &str, default: &str) -> String {
    old.get(key)
        .and_then(Value::as_str)
        .unwrap_or(default)
        .to_string()
}

fn bool_field(old: &serde_json::Map<String, Value>, key: &str, default: bool) -> bool {
    old.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn i32_field(old: &serde_json::Map<String, Value>, key: &str, default: i32) -> i32 {
    old.get(key)
        .and_then(Value::as_i64)
        .map(|n| n as i32)
        .unwrap_or(default)
}

fn u32_field(old: &serde_json::Map<String, Value>, key: &str, default: u32) -> u32 {
    old.get(key)
        .and_then(Value::as_u64)
        .map(|n| n as u32)
        .unwrap_or(default)
}

fn u32_field_obj(g: &Value, key: &str, default: u32) -> u32 {
    g.get(key)
        .and_then(Value::as_u64)
        .map(|n| n as u32)
        .unwrap_or(default)
}

fn u64_field_obj(g: &Value, key: &str, default: u64) -> u64 {
    g.get(key).and_then(Value::as_u64).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_legacy(dir: &Path, json: &str) {
        std::fs::write(dir.join("games.json"), json).unwrap();
    }

    #[test]
    fn needs_migration_when_games_json_and_no_split_library() {
        let dir = std::env::temp_dir().join(format!(
            "mq_mig_need_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("games.json"), r#"{ "games": [] }"#).unwrap();
        assert!(library_empty_or_missing(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn needs_migration_false_when_library_populated() {
        let dir = std::env::temp_dir().join(format!(
            "mq_mig_no_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("games.json"), r#"{ "games": [] }"#).unwrap();
        std::fs::write(
            dir.join(Library::FILE_NAME),
            r#"{ "version": 1, "servers": [], "games": [{ "id": "00000000-0000-0000-0000-000000000001", "name": "G" }] }"#,
        )
        .unwrap();
        assert!(!library_empty_or_missing(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_builds_split_config_from_legacy() {
        let dir = std::env::temp_dir().join(format!(
            "mq_mig_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        write_legacy(
            &dir,
            r#"{
  "theme": "Light",
  "sortMode": "recent",
  "servers": [{ "name": "Live", "url": "http://h/", "pcbid": "ABC" }],
  "games": [{
    "name": "IIDX",
    "server": "Live",
    "folder": "C:/g",
    "launchCount": 3,
    "playSeconds": 120
  }]
}"#,
        );
        let cfg = migrate_from_path(&dir.join("games.json")).unwrap();
        assert_eq!(cfg.settings.theme, "Light");
        assert_eq!(cfg.settings.sort_mode, "recent");
        assert_eq!(cfg.library.servers.len(), 1);
        assert_eq!(cfg.library.games.len(), 1);
        assert_eq!(
            cfg.library.games[0].server_id,
            Some(cfg.library.servers[0].id)
        );
        assert_eq!(cfg.stats.games.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
