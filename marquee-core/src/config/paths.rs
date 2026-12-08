use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

pub fn base_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

const APP_DIR: &str = "MarqueeLauncher";

/// Settings, library and stats: `%APPDATA%\MarqueeLauncher`.
fn roaming_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
}

/// Downscaled art, re-creatable at will: `%LOCALAPPDATA%\MarqueeLauncher`.
fn local_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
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
/// 1. Probe the exe's directory and up to 4 ancestors, then the working directory
///    and up to 2 ancestors, for an existing `settings.json` / `library.json` /
///    `stats.json`. First hit wins → portable mode, config lives next to (or above)
///    the exe.
/// 2. No hint found → `%APPDATA%\MarqueeLauncher`, falling back to the exe's
///    directory if that is unavailable.
///
/// Footgun to be aware of: the ancestor probe means a stray `settings.json` in a
/// directory *above* the exe (e.g. a parent "Games" folder) captures the config dir
/// for every launch from that tree. If the launcher seems to load someone else's
/// config, check the ancestors of the exe for leftover config files — the chosen
/// dir is logged at startup ("config_dir=…").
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
    let cwd = std::env::current_dir().unwrap_or_default();
    let is_hint = |d: &Path| {
        d.join("settings.json").exists()
            || d.join("library.json").exists()
            || d.join("stats.json").exists()
    };
    if let Some(dir) = base
        .ancestors()
        .take(5)
        .chain(cwd.ancestors().take(3))
        .find(|d| is_hint(d))
    {
        return dir.to_path_buf();
    }
    roaming_dir().unwrap_or(base)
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
