//! Discover the Linux Spice2x runner and read its saved game library.
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedGame {
    pub path: PathBuf,
    pub name: String,
    pub model: String,
    pub profile: String,
}

#[cfg(target_os = "linux")]
fn find_binary_in(path_env: Option<&std::ffi::OsStr>, home: Option<&Path>) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    path_env
        .into_iter()
        .flat_map(std::env::split_paths)
        .chain(home.map(|p| p.join(".local/bin")))
        .map(|dir| dir.join("spice2tux"))
        .find(|bin| {
            fs::metadata(bin).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        // A relative PATH entry must still work after changing to the game directory.
        .and_then(|bin| std::path::absolute(bin).ok())
}

#[cfg(target_os = "linux")]
pub fn find_binary() -> Option<PathBuf> {
    find_binary_in(
        std::env::var_os("PATH").as_deref(),
        std::env::var_os("HOME").as_deref().map(Path::new),
    )
}

#[cfg(not(target_os = "linux"))]
pub fn find_binary() -> Option<PathBuf> {
    None
}

pub fn available() -> bool {
    find_binary().is_some()
}

#[cfg(target_os = "linux")]
fn games_path_in(data_home: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    let data = data_home
        .filter(|dir| dir.is_absolute())
        .map(Path::to_owned)
        .or_else(|| home.map(|dir| dir.join(".local/share")))?;
    Some(data.join("spice2tux/games.json"))
}

#[cfg(target_os = "linux")]
pub fn games_path() -> Option<PathBuf> {
    games_path_in(
        std::env::var_os("XDG_DATA_HOME").as_deref().map(Path::new),
        std::env::var_os("HOME").as_deref().map(Path::new),
    )
}

#[cfg(not(target_os = "linux"))]
pub fn games_path() -> Option<PathBuf> {
    None
}

pub fn load_games_from(path: &Path) -> Result<Vec<SavedGame>, String> {
    #[derive(serde::Deserialize)]
    struct Entry {
        path: String,
        name: Option<String>,
        model: Option<String>,
        profile: Option<String>,
    }

    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Cannot read {}: {e}", path.display())),
    };
    let entries: Vec<Entry> = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Cannot parse {}: {e}", path.display()))?;
    let mut seen = HashSet::new();
    let mut games = Vec::new();
    for entry in entries {
        let path = entry.path.trim();
        if path.is_empty() || !seen.insert(crate::library::norm_path(path)) {
            continue;
        }
        let path = PathBuf::from(path);
        let name = entry.name.as_deref().unwrap_or_default().trim();
        games.push(SavedGame {
            name: if name.is_empty() {
                crate::scan::leaf_name(&path)
            } else {
                name.to_owned()
            },
            path,
            model: entry.model.unwrap_or_default(),
            profile: entry.profile.unwrap_or_default(),
        });
    }
    Ok(games)
}

pub fn saved_games() -> Result<Vec<SavedGame>, String> {
    match games_path() {
        Some(path) => load_games_from(&path),
        None => Ok(Vec::new()),
    }
}

/// Keep Windows executable names in the library, including for legacy Linux hosts.
pub fn detected_exe(folder: &Path) -> String {
    let present = |name: &str| {
        folder.join(format!("{name}.exe")).is_file()
            || (cfg!(target_os = "linux") && folder.join(name).is_file())
    };
    if present("spice") && !present("spice64") {
        "spice.exe".into()
    } else {
        "spice64.exe".into()
    }
}

#[cfg(target_os = "linux")]
fn gui_command(bin: &Path, folder: Option<&Path>) -> std::process::Command {
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;

    let mut cmd = crate::platform::linux_command(bin);
    cmd.arg("--gui");
    if let Some(dir) = folder.filter(|p| !p.as_os_str().is_empty() && p.is_dir()) {
        cmd.arg("--game").arg(dir);
    }
    cmd.process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

#[cfg(target_os = "linux")]
pub fn open_gui(folder: Option<&Path>) -> Result<(), String> {
    let bin = find_binary().ok_or(
        "spice2tux is not installed. Install spice2tux-bin (AUR) or place spice2tux on PATH.",
    )?;
    let mut child = gui_command(&bin, folder)
        .spawn()
        .map_err(|e| format!("Cannot start {}: {e}", bin.display()))?;
    // Reap the GUI on exit without blocking the launcher or tracking it as a game.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn open_gui(_: Option<&Path>) -> Result<(), String> {
    Err("spice2tux is only available on Linux.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("spice2tux test {}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn library_preserves_first_entry_and_fills_missing_metadata() {
        let dir = temp_dir();
        let path = dir.join("games.json");
        fs::write(
            &path,
            r#"[
                {"path":"  ", "name":"skip"},
                {"path":""},
                {"path":"/games/IIDX", "name":" IIDX 32 ", "model":"LDJ", "profile":"custom"},
                {"path":"\\GAMES\\iidx\\", "name":"duplicate"},
                {"path":"/games/My_Game/contents", "name":" ", "model":null, "profile":""},
                {"path":"/games/A", "name":null, "model":"", "profile":null},
                {"path":"/games/B"}
            ]"#,
        )
        .unwrap();
        let games = load_games_from(&path).unwrap();
        assert_eq!(games.len(), 4);
        assert_eq!(
            games[0],
            SavedGame {
                path: "/games/IIDX".into(),
                name: "IIDX 32".into(),
                model: "LDJ".into(),
                profile: "custom".into(),
            }
        );
        for (game, expected) in games[1..].iter().zip(["My Game", "A", "B"]) {
            assert_eq!(game.name, expected);
            assert!(game.model.is_empty() && game.profile.is_empty());
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_library_is_empty_but_read_and_parse_errors_include_the_path() {
        let dir = temp_dir();
        let path = dir.join("games.json");
        assert_eq!(load_games_from(&path), Ok(Vec::new()));
        for invalid in ["[", "{}", r#"[{"path":42}]"#] {
            fs::write(&path, invalid).unwrap();
            let err = load_games_from(&path).unwrap_err();
            assert!(err.contains("parse") && err.contains("games.json"), "{err}");
        }
        let err = load_games_from(&dir).unwrap_err();
        assert!(
            err.contains("read") && err.contains(&dir.display().to_string()),
            "{err}"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_lone_32_bit_install_overrides_the_default() {
        let dir = temp_dir();
        assert_eq!(detected_exe(&dir), "spice64.exe");
        fs::write(dir.join("spice.exe"), []).unwrap();
        assert_eq!(detected_exe(&dir), "spice.exe");
        fs::write(dir.join("spice64.exe"), []).unwrap();
        assert_eq!(detected_exe(&dir), "spice64.exe");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn detects_legacy_hosts_and_prefers_64_bit_when_both_exist() {
        let dir = temp_dir();
        fs::write(dir.join("spice"), []).unwrap();
        assert_eq!(detected_exe(&dir), "spice.exe");
        fs::write(dir.join("spice64"), []).unwrap();
        assert_eq!(detected_exe(&dir), "spice64.exe");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn lookup_follows_executable_symlinks_in_path_order_before_home() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = temp_dir();
        let home_bin = dir.join(".local/bin");
        let fallback = home_bin.join("spice2tux");
        fs::create_dir_all(&home_bin).unwrap();
        fs::write(&fallback, []).unwrap();
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(find_binary_in(None, Some(&dir)), None);
        fs::set_permissions(&fallback, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(find_binary_in(None, Some(&dir)), Some(fallback.clone()));

        let first = dir.join("first");
        let second = dir.join("second");
        fs::create_dir_all(first.join("spice2tux")).unwrap();
        fs::create_dir(&second).unwrap();
        let path = std::env::join_paths([&first, &second]).unwrap();
        let lookup = || find_binary_in(Some(&path), Some(&dir));
        let link = second.join("spice2tux");
        symlink(&fallback, &link).unwrap();
        assert_eq!(lookup(), Some(link.clone()));
        fs::remove_dir(first.join("spice2tux")).unwrap();
        fs::write(first.join("spice2tux"), []).unwrap();
        assert_eq!(lookup(), Some(link.clone()));
        fs::remove_file(link).unwrap();
        assert_eq!(lookup(), Some(fallback.clone()));
        fs::set_permissions(first.join("spice2tux"), fs::Permissions::from_mode(0o711)).unwrap();
        let path = std::env::join_paths([&first, &home_bin]).unwrap();
        assert_eq!(
            find_binary_in(Some(&path), None),
            Some(first.join("spice2tux"))
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn only_an_absolute_data_home_overrides_the_default() {
        let home = Path::new("/home/test");
        for data in [None, Some(Path::new("")), Some(Path::new("relative"))] {
            assert_eq!(
                games_path_in(data, Some(home)),
                Some(home.join(".local/share/spice2tux/games.json"))
            );
        }
        assert_eq!(
            games_path_in(Some(Path::new("/data")), None),
            Some("/data/spice2tux/games.json".into())
        );
        assert_eq!(games_path_in(None, None), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn gui_selects_only_existing_game_directories() {
        let dir = temp_dir();
        let bin = dir.join("spice2tux");
        fs::write(&bin, []).unwrap();
        for folder in [
            None,
            Some(Path::new("")),
            Some(bin.as_path()),
            Some(&dir.join("missing")),
        ] {
            let cmd = gui_command(&bin, folder);
            assert_eq!(cmd.get_program(), bin);
            assert_eq!(cmd.get_args().collect::<Vec<_>>(), ["--gui"]);
        }
        let cmd = gui_command(&bin, Some(&dir));
        assert_eq!(
            cmd.get_args().collect::<Vec<_>>(),
            ["--gui", "--game", dir.to_str().unwrap()]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn linux_integration_is_unavailable() {
        assert!(!available());
        assert_eq!(games_path(), None);
        assert_eq!(saved_games(), Ok(Vec::new()));
        assert!(open_gui(None).is_err());
    }
}
