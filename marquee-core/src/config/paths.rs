use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

/// The AppImage mount disappears at exit. Use the outer file for portable
/// data and login entries. Ignore paths inherited from other applications.
pub(crate) fn launcher_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    #[cfg(target_os = "linux")]
    if let (Some(dir), Some(image)) = (std::env::var_os("APPDIR"), std::env::var_os("APPIMAGE")) {
        if exe == Path::new(&dir).join("usr/bin/MarqueeLauncher") && Path::new(&image).is_absolute()
        {
            return Ok(image.into());
        }
    }
    Ok(exe)
}

pub fn base_dir() -> PathBuf {
    launcher_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

const APP_DIR: &str = "MarqueeLauncher";

/// Settings, library and stats: `%APPDATA%\MarqueeLauncher`.
#[cfg(windows)]
fn roaming_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
}

/// Downscaled art, re-creatable at will: `%LOCALAPPDATA%\MarqueeLauncher`.
#[cfg(windows)]
fn local_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
}

#[cfg(target_os = "linux")]
fn xdg(var: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(fallback)))
        .map(|p| p.join(APP_DIR))
}

#[cfg(target_os = "linux")]
fn roaming_dir() -> Option<PathBuf> {
    xdg("XDG_CONFIG_HOME", ".config")
}

#[cfg(target_os = "linux")]
fn local_dir() -> Option<PathBuf> {
    xdg("XDG_CACHE_HOME", ".cache")
}

static CONFIG_DIR: OnceLock<PathBuf> = OnceLock::new();
static CONFIG_DIR_OVERRIDE: RwLock<Option<PathBuf>> = RwLock::new(None);

/// Override the config, cache, and log root for this process (intended for
/// end-to-end tests and sandboxed runs). Pass `None` to restore normal lookup.
pub fn set_config_dir_override(dir: Option<PathBuf>) {
    *CONFIG_DIR_OVERRIDE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dir;
}

fn config_dir_override() -> Option<PathBuf> {
    CONFIG_DIR_OVERRIDE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = config_dir_override() {
        return dir;
    }
    CONFIG_DIR.get_or_init(resolve_config_dir).clone()
}

/// Portable-vs-roaming config resolution, decided once per process:
///
/// 0. If `MARQUEE_CONFIG_DIR` is set and non-empty, use that directory directly.
/// 1. The exe's directory if it has a launcher config file (or a broken one
///    with a config file's name, so portable setups aren't silently redirected).
/// 2. Up to 4 ancestors of the exe's directory, then the working directory and
///    up to 2 ancestors, ONLY if the file parses as a launcher config file (so
///    another app's `settings.json` cannot hijack the config directory).
/// 3. `%APPDATA%\MarqueeLauncher`, falling back to the exe's directory if that
///    is unavailable.
fn resolve_config_dir() -> PathBuf {
    // Safety net: unit tests must NEVER read or write the live config. Without this,
    // any test that reaches config_dir() (e.g. through save_*/fixup_ids) falls through
    // to %APPDATA%\MarqueeLauncher and clobbers the user's real library/stats.
    if cfg!(test) {
        return std::env::temp_dir().join(format!("marquee-test-config-{}", std::process::id()));
    }
    if let Some(env_dir) = std::env::var_os("MARQUEE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir);
    }
    let base = base_dir();
    if has_launcher_config(&base, true) {
        return base;
    }
    // A shell's working directory should never select a library on Linux.
    #[cfg(windows)]
    let cwd = std::env::current_dir().unwrap_or_default();
    #[cfg(windows)]
    if let Some(dir) = base
        .ancestors()
        .skip(1)
        .take(4)
        .chain(cwd.ancestors().take(3))
        .find(|d| has_launcher_config(d, false))
    {
        return dir.to_path_buf();
    }
    roaming_dir().unwrap_or(base)
}

fn has_launcher_config(dir: &Path, accept_unparseable: bool) -> bool {
    const FILES: [&str; 3] = ["settings.json", "library.json", "stats.json"];
    const SETTINGS_KEYS: [&str; 6] = [
        "second_screen",
        "force_stop_hotkey",
        "update_before_launch",
        "kiosk_pin",
        "ui_zoom",
        "marquee_tile_scale",
    ];
    for name in FILES {
        let path = dir.join(name);
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > 32 * 1024 * 1024 {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            if accept_unparseable {
                return true;
            }
            continue;
        };
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        let parsed = std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| json5::from_str::<serde_json::Value>(s).ok());
        let Some(val) = parsed else {
            if accept_unparseable {
                return true;
            }
            continue;
        };
        let Some(obj) = val.as_object() else {
            continue;
        };
        if !obj
            .get("version")
            .and_then(serde_json::Value::as_u64)
            .is_some_and(|v| v >= 1)
        {
            continue;
        }
        let matches = match name {
            "settings.json" => SETTINGS_KEYS.iter().any(|k| obj.contains_key(*k)),
            "library.json" => obj.contains_key("games") || obj.contains_key("servers"),
            _ => obj.get("games").is_some_and(serde_json::Value::is_object),
        };
        if matches {
            return true;
        }
    }
    false
}

pub fn log_path() -> PathBuf {
    config_dir().join("launcher.log")
}

pub fn cache_dir() -> PathBuf {
    config_dir().join("spice-cache")
}

pub fn steam_art_dir() -> PathBuf {
    if let Some(dir) = config_dir_override() {
        return dir.join("steam-art");
    }
    if let Some(env_dir) = std::env::var_os("MARQUEE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir).join("steam-art");
    }
    local_dir()
        .map(|d| d.join("steam-art"))
        .unwrap_or_else(|| config_dir().join("steam-art"))
}

pub fn art_cache_dir() -> PathBuf {
    if let Some(dir) = config_dir_override() {
        return dir.join("art-cache");
    }
    if let Some(env_dir) = std::env::var_os("MARQUEE_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(env_dir).join("art-cache");
    }
    local_dir()
        .map(|d| d.join("art-cache"))
        .unwrap_or_else(|| config_dir().join("art-cache"))
}

pub fn cache_version() -> Option<String> {
    std::fs::read_to_string(cache_dir().join("spicever.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn ensure_parent(path: &Path) {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
}

pub fn reset_log() {
    let path = log_path();
    ensure_parent(&path);
    if path.exists() {
        let mut prev = path.clone().into_os_string();
        prev.push(".prev");
        let _ = std::fs::rename(&path, PathBuf::from(prev));
    }
    let _ = std::fs::write(&path, "");
}

pub fn write_log_line(line: &str) {
    use std::io::Write;
    // Hold one appended handle for the process instead of opening+closing the file per line,
    // and serialize writes under the lock so concurrent threads can't interleave lines.
    // Unbuffered (append) keeps the same crash durability as the old open/write/close.
    static LOG: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);
    let mut guard = LOG
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if guard.is_none() {
        let path = log_path();
        ensure_parent(&path);
        *guard = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
    }
    if let Some(f) = guard.as_mut() {
        let _ = writeln!(f, "{line}");
    }
}

pub fn append_log(message: String) {
    log::info!(target: "updater", "{message}");
}
