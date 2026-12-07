use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

pub fn base_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

const APP_DIR: &str = "MarqueeLauncher";

/// Settings, library and stats: `%APPDATA%` on Windows, the XDG config home
/// on Linux, Application Support on macOS.
#[cfg(windows)]
fn roaming_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
}

/// Downscaled art, re-creatable at will: `%LOCALAPPDATA%` on Windows, the XDG
/// cache home on Linux, Caches on macOS.
#[cfg(windows)]
fn local_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join(APP_DIR))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn roaming_dir() -> Option<PathBuf> {
    xdg_dir(
        std::env::var_os("XDG_CONFIG_HOME"),
        std::env::var_os("HOME"),
        ".config",
    )
    .map(|d| d.join(APP_DIR))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn local_dir() -> Option<PathBuf> {
    xdg_dir(
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
        ".cache",
    )
    .map(|d| d.join(APP_DIR))
}

#[cfg(target_os = "macos")]
fn roaming_dir() -> Option<PathBuf> {
    mac_dir(std::env::var_os("HOME"), "Application Support")
}

#[cfg(target_os = "macos")]
fn local_dir() -> Option<PathBuf> {
    mac_dir(std::env::var_os("HOME"), "Caches")
}

#[cfg(not(any(windows, unix)))]
fn roaming_dir() -> Option<PathBuf> {
    None
}

#[cfg(not(any(windows, unix)))]
fn local_dir() -> Option<PathBuf> {
    None
}

/// An XDG base directory: the variable when it holds an absolute path (the
/// spec says to ignore a relative one), else `$HOME/<home_rel>`.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
pub(crate) fn xdg_dir(
    var: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    home_rel: &str,
) -> Option<PathBuf> {
    var.filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| non_empty_home(home).map(|h| h.join(home_rel)))
}

/// `$HOME/Library/<sub>/MarqueeLauncher`.
#[cfg(any(target_os = "macos", test))]
fn mac_dir(home: Option<std::ffi::OsString>, sub: &str) -> Option<PathBuf> {
    non_empty_home(home).map(|h| h.join("Library").join(sub).join(APP_DIR))
}

#[cfg(any(unix, test))]
fn non_empty_home(home: Option<std::ffi::OsString>) -> Option<PathBuf> {
    home.filter(|h| !h.is_empty()).map(PathBuf::from)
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
/// 2. No hint found → `%APPDATA%\MarqueeLauncher` (roaming; on Linux
///    `$XDG_CONFIG_HOME/MarqueeLauncher`, on macOS Application Support),
///    falling back to the exe's directory if that is unavailable.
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn os(s: &str) -> Option<OsString> {
        Some(OsString::from(s))
    }

    #[test]
    fn xdg_variable_wins_when_absolute() {
        let abs = std::env::temp_dir().join("xdg-conf");
        assert_eq!(
            xdg_dir(
                Some(abs.clone().into_os_string()),
                os("/home/me"),
                ".config"
            ),
            Some(abs)
        );
    }

    #[test]
    fn xdg_falls_back_to_home_when_unset_empty_or_relative() {
        let home = std::env::temp_dir().join("home-me");
        let h = || Some(home.clone().into_os_string());
        let want = Some(home.join(".cache"));
        assert_eq!(xdg_dir(None, h(), ".cache"), want);
        assert_eq!(xdg_dir(os(""), h(), ".cache"), want);
        assert_eq!(xdg_dir(os("relative/cache"), h(), ".cache"), want);
    }

    #[test]
    fn xdg_without_home_is_none() {
        assert_eq!(xdg_dir(None, None, ".config"), None);
        assert_eq!(xdg_dir(os(""), os(""), ".config"), None);
    }

    #[test]
    fn mac_dirs_live_under_library() {
        let home = std::env::temp_dir().join("home-mac");
        assert_eq!(
            mac_dir(Some(home.clone().into_os_string()), "Caches"),
            Some(home.join("Library").join("Caches").join("MarqueeLauncher"))
        );
        assert_eq!(mac_dir(None, "Caches"), None);
    }
}
