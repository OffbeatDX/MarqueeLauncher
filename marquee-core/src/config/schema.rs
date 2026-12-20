use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) fn is_false(b: &bool) -> bool {
    !*b
}
pub(crate) fn is_true(b: &bool) -> bool {
    *b
}
pub(crate) fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}
pub(crate) fn is_zero_u64(n: &u64) -> bool {
    *n == 0
}
/// Volume default. A missing field must mean 100%, not serde's `0` — an old
/// settings file would otherwise come back silent.
pub(crate) fn full_volume() -> u32 {
    100
}
pub(crate) fn is_full_volume(n: &u32) -> bool {
    *n == full_volume()
}
/// Marquee tile scale default. A missing field must mean 1.0, not serde's `0.0` —
/// that would collapse the tiles to nothing.
pub(crate) fn unit_scale() -> f32 {
    1.0
}
/// Bounds for the pinch-zoomed marquee tile scale, applied on load.
pub const MARQUEE_TILE_SCALE_MIN: f32 = 0.6;
pub const MARQUEE_TILE_SCALE_MAX: f32 = 1.8;

pub const THEME_DARK: &str = "Dark";
pub const THEME_LIGHT: &str = "Light";
pub const THEMES: &[&str] = &[THEME_DARK, THEME_LIGHT];

pub const SORT_MANUAL: &str = "manual";
pub const SORT_RECENT: &str = "recent";
pub const SORT_MOST_PLAYED: &str = "most-played";
pub const SORT_MODES: &[&str] = &[SORT_MANUAL, SORT_RECENT, SORT_MOST_PLAYED];

pub fn is_dark_theme(theme: &str) -> bool {
    theme != THEME_LIGHT
}

pub const FAVORITE_RGB: (u8, u8, u8) = (0xff, 0x4d, 0xb8);

#[derive(Debug, Clone, Copy)]
pub struct ActionDef {
    pub id: &'static str,
    pub label: &'static str,
    pub category: &'static str,
    pub default_kb: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub theme: String,
    /// Interface size in percent, or 0 for Auto (see `zoom.rs`).
    pub ui_zoom: u32,
    pub fullscreen: bool,
    pub update_before_launch: bool,
    pub include_pre_releases: bool,
    pub second_screen: bool,
    pub second_screen_monitor: i32,
    pub second_screen_no_touch: bool,
    /// Keep the touchscreen assigned to the marquee's monitor, and to the
    /// primary while a game with `GameEntry::touch_main` runs (touchroute.rs).
    pub touch_routing: bool,
    pub force_stop_hotkey: String,
    pub sort_mode: String,
    pub attract: bool,
    pub attract_idle_secs: u32,
    pub attract_step_secs: u32,
    pub attract_shuffle: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub steam_libraries: Vec<String>,
    pub log_level: String,
    pub clock_12h: bool,
    pub keypad_right_phone: bool,
    pub keypad_left_phone: bool,
    pub keypad_right_random: bool,
    pub keypad_left_random: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub kiosk_pin: String,
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub kiosk_unlock_secs: u32,
    pub relaunch_on_crash: bool,
    pub launcher_updates: bool,
    /// Interface sounds (src/sound/). Off by default: an experiment.
    pub ui_sounds: bool,
    /// Index into `sound::LEVELS`; out of range falls back to the default.
    pub ui_sound_level: u32,
    /// Controllers the quick-bind offer was told never to ask about again.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignored_pads: Vec<String>,
    // Audio routing for the bundled Marquee ASIO driver (see asio/ crates).
    //
    // DEPRECATED — these moved to `asio-settings.json`, which the standalone
    // tray app shares (marquee_asio_shared::AsioSettings). They remain here
    // only so an existing settings.json can be read once and seeded across
    // (`config::migrate_asio_settings`), which also resets them to their
    // defaults; every field skips serializing at its default, so they drop out
    // of the file on the first save after that and never come back. Nothing
    // outside the migration may read them.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asio_downstream_driver: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub asio_buffer_frames: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub asio_mirror_enabled: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub asio_mirror_device: String,
    #[serde(default = "full_volume", skip_serializing_if = "is_full_volume")]
    pub asio_output_volume: u32,
    #[serde(default = "full_volume", skip_serializing_if = "is_full_volume")]
    pub asio_loopback_volume: u32,
    /// Marquee tile size multiplier, set by pinch-zoom on the touch panel.
    /// Clamped to [MARQUEE_TILE_SCALE_MIN, MARQUEE_TILE_SCALE_MAX] on load.
    #[serde(default = "unit_scale")]
    pub marquee_tile_scale: f32,
    pub bindings: Bindings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            version: 1,
            theme: THEME_DARK.to_string(),
            ui_zoom: 0,
            fullscreen: true,
            update_before_launch: crate::platform::HAS_SPICE_UPDATER,
            include_pre_releases: false,
            second_screen: crate::platform::HAS_SUBSCREEN,
            second_screen_monitor: -1,
            second_screen_no_touch: false,
            touch_routing: false,
            force_stop_hotkey: "Ctrl+Shift+F12".to_string(),
            sort_mode: SORT_MANUAL.to_string(),
            attract: false,
            attract_idle_secs: 120,
            attract_step_secs: 8,
            attract_shuffle: false,
            steam_libraries: Vec::new(),
            log_level: "info".to_string(),
            clock_12h: false,
            keypad_right_phone: false,
            keypad_left_phone: false,
            keypad_right_random: false,
            keypad_left_random: false,
            kiosk_pin: String::new(),
            kiosk_unlock_secs: 0,
            relaunch_on_crash: false,
            launcher_updates: false,
            ui_sounds: false,
            ui_sound_level: crate::sound::DEFAULT_LEVEL,
            ignored_pads: Vec::new(),
            asio_downstream_driver: String::new(),
            asio_buffer_frames: 0,
            asio_mirror_enabled: false,
            asio_mirror_device: String::new(),
            asio_output_volume: 100,
            asio_loopback_volume: 100,
            marquee_tile_scale: 1.0,
            bindings: Bindings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Bindings {
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub keyboard: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub controllers: Vec<ControllerProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ControllerProfile {
    pub id: String,
    pub name: String,
    pub relative_axis: bool,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub bindings: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub version: u32,
    pub servers: Vec<ServerProfile>,
    pub games: Vec<GameEntry>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            version: 1,
            servers: Vec::new(),
            games: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ServerProfile {
    pub id: Uuid,
    pub name: String,
    pub url: String,
    pub pcbid: String,
    #[serde(skip_serializing_if = "is_false")]
    pub segatools: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub keychip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct GameEntry {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_id: Option<Uuid>,
    pub folder: String,
    pub exe: String,
    pub icon_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub generic: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub segatools: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub track_image: String,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub steam_appid: u32,
    #[serde(skip_serializing_if = "is_true")]
    pub auto_update: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub screen_rotation: Option<i32>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub favorite: bool,
    /// While this game runs, assign the touchscreen to the primary monitor
    /// (its subscreen is drawn there). Only with `Settings::touch_routing`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub touch_main: bool,
}

impl Default for GameEntry {
    fn default() -> Self {
        Self {
            id: Uuid::nil(),
            name: String::new(),
            server_id: None,
            folder: String::new(),
            exe: "spice64.exe".to_string(),
            icon_path: String::new(),
            banner: None,
            args: Vec::new(),
            generic: false,
            segatools: false,
            track_image: String::new(),
            steam_appid: 0,
            auto_update: crate::platform::HAS_SPICE_UPDATER,
            screen_rotation: None,
            favorite: false,
            touch_main: false,
        }
    }
}

impl GameEntry {
    pub fn is_spice(&self) -> bool {
        !self.generic && !self.segatools && self.steam_appid == 0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Stats {
    pub version: u32,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub games: BTreeMap<Uuid, GameStats>,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            version: 1,
            games: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GameStats {
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub launch_count: u32,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub last_played: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub play_seconds: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub last_session: u64,
    #[serde(skip_serializing_if = "is_zero_u64")]
    pub longest_session: u64,
    /// Playtime per local calendar day, "YYYY-MM-DD" -> seconds, for the
    /// activity heatmaps. Kept to the last `HISTORY_DAYS` days. An additive
    /// field with no version bump, so an older build still loads the file (and
    /// just drops the history when it next saves).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub days: BTreeMap<String, u64>,
}

pub const ACTIONS: &[ActionDef] = &[
    ActionDef {
        id: "nav-left",
        label: "Browse left",
        category: "Navigation",
        default_kb: "ArrowLeft",
    },
    ActionDef {
        id: "nav-right",
        label: "Browse right",
        category: "Navigation",
        default_kb: "ArrowRight",
    },
    // Up/down move between controls in panels and dialogs, freeing left/right
    // to change the focused control's value. Unused in the carousel.
    ActionDef {
        id: "nav-up",
        label: "Menu up",
        category: "Navigation",
        default_kb: "ArrowUp",
    },
    ActionDef {
        id: "nav-down",
        label: "Menu down",
        category: "Navigation",
        default_kb: "ArrowDown",
    },
    ActionDef {
        id: "page-left",
        label: "Jump left",
        category: "Navigation",
        default_kb: "PageUp",
    },
    ActionDef {
        id: "page-right",
        label: "Jump right",
        category: "Navigation",
        default_kb: "PageDown",
    },
    ActionDef {
        id: "launch",
        label: "Launch / select",
        category: "Game",
        default_kb: "Enter",
    },
    ActionDef {
        id: "config",
        label: "spice2x config",
        category: "Game",
        default_kb: "C",
    },
    ActionDef {
        id: "edit",
        label: "Edit game",
        category: "Game",
        default_kb: "E",
    },
    ActionDef {
        id: "folder",
        label: "Open folder",
        category: "Game",
        default_kb: "O",
    },
    ActionDef {
        id: "favorite",
        label: "Toggle favorite",
        category: "Game",
        default_kb: "F",
    },
    ActionDef {
        id: "select",
        label: "Select game",
        category: "Game",
        default_kb: "Space",
    },
    ActionDef {
        id: "remove",
        label: "Remove game",
        category: "Game",
        default_kb: "Delete",
    },
    ActionDef {
        id: "move-left",
        label: "Move game left",
        category: "Game",
        default_kb: "Shift+ArrowLeft",
    },
    ActionDef {
        id: "move-right",
        label: "Move game right",
        category: "Game",
        default_kb: "Shift+ArrowRight",
    },
    ActionDef {
        id: "settings",
        label: "Open settings",
        category: "App",
        default_kb: "S",
    },
    ActionDef {
        id: "controls",
        label: "Open controls",
        category: "App",
        default_kb: "K",
    },
    ActionDef {
        id: "stats",
        label: "Open stats",
        category: "App",
        default_kb: "",
    },
    ActionDef {
        id: "search",
        label: "Search",
        category: "App",
        default_kb: "/",
    },
    ActionDef {
        id: "fullscreen",
        label: "Fullscreen",
        category: "App",
        default_kb: "F11",
    },
    ActionDef {
        id: "back",
        label: "Back / close",
        category: "App",
        default_kb: "Escape",
    },
];

pub fn default_kb(action: &str) -> &'static str {
    ACTIONS
        .iter()
        .find(|a| a.id == action)
        .map(|a| a.default_kb)
        .unwrap_or("")
}
