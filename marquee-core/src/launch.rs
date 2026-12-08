use crate::config::{GameEntry, ServerProfile};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How a launched game exited, so callers can distinguish a crash from a clean
/// exit. `via_image_watch` means we only observed the game through the image
/// watcher (spice-via-bat/elevated) and never had a real exit code.
pub struct ExitInfo {
    pub code: Option<i32>,
    pub via_image_watch: bool,
}

pub fn tokenize(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for c in line.chars() {
        if c == '"' {
            in_quotes = !in_quotes;
        } else if c.is_whitespace() && !in_quotes {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

pub fn tokenize_args(game_args: &[String]) -> Vec<String> {
    game_args.iter().flat_map(|l| tokenize(l)).collect()
}

pub fn compose_args(
    game_args: &[String],
    server: &ServerProfile,
    config_mode: bool,
) -> Vec<String> {
    let tokens = tokenize_args(game_args);
    let mut args: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        if tokens[i] == "-url" || tokens[i] == "-p" {
            if i + 1 < tokens.len() && !tokens[i + 1].starts_with('-') {
                i += 1;
            }
            i += 1;
            continue;
        }
        args.push(tokens[i].clone());
        i += 1;
    }
    args.push("-url".into());
    args.push(server.url.clone());
    if !server.pcbid.trim().is_empty() {
        args.push("-p".into());
        args.push(server.pcbid.clone());
    }
    if config_mode {
        args.push("-cfg".into());
    }
    args
}

/// Write the app → driver handoff (`asio.json`) for the game about to start.
/// The Marquee ASIO driver reads it at `init` inside the game process; it's
/// ignored entirely unless the game's args select the driver. Failures are
/// logged, never fatal — the driver falls back to its defaults.
///
/// The tray app writes the same file from the same settings when nothing is
/// launching it, so a game started by hand still gets the user's choices.
pub fn write_asio_config(asio: &marquee_asio_shared::AsioSettings, game: &GameEntry) {
    let id = game.id.to_string();
    let cfg = asio.to_config(Some((&id, &game.name)));
    let path = marquee_asio_shared::config_path();
    if let Err(e) = marquee_asio_shared::atomic_write_json(&path, &cfg) {
        log::warn!("asio: failed to write {}: {e}", path.display());
    }
}

pub fn launch_game(
    game: &GameEntry,
    server: &ServerProfile,
    config_mode: bool,
    cancel_watch: Arc<AtomicBool>,
    on_exit: impl FnOnce(ExitInfo) + Send + 'static,
    on_elevated: impl FnOnce() + Send + 'static,
) -> Result<(u32, Option<String>), String> {
    if game.generic {
        return launch_generic(game, cancel_watch, on_exit);
    }
    if game.segatools {
        return launch_segatools(game, server, cancel_watch, on_exit);
    }
    if game.steam_appid > 0 {
        return launch_steam(game, cancel_watch, on_exit);
    }

    let folder = Path::new(&game.folder);
    if game.folder.trim().is_empty() || !folder.is_dir() {
        return Err(format!("Game folder not found: {}", game.folder));
    }
    let rel_exe = safe_relative_exe(&game.exe)?;
    let exe = folder.join(rel_exe);
    if !exe.exists() {
        return Err(format!("{} not found in {}", game.exe, game.folder));
    }

    let args = compose_args(&game.args, server, config_mode);
    let child = Command::new(&exe)
        .current_dir(folder)
        .args(&args)
        .spawn()
        .map_err(|e| format!("Launch failed: {e}"))?;
    let image = Path::new(&game.exe)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned);
    let pid = track_child(
        Some(child),
        image.clone(),
        Duration::ZERO,
        cancel_watch,
        on_exit,
        on_elevated,
    );
    Ok((pid, image))
}

fn launch_generic(
    game: &GameEntry,
    cancel_watch: Arc<AtomicBool>,
    on_exit: impl FnOnce(ExitInfo) + Send + 'static,
) -> Result<(u32, Option<String>), String> {
    if game.exe.trim().is_empty() {
        return Err("No program set — edit this game to choose one".into());
    }
    let target = Path::new(&game.exe);
    if !target.exists() {
        return Err(format!("Not found: {}", game.exe));
    }

    let dir: PathBuf = if !game.folder.trim().is_empty() && Path::new(&game.folder).is_dir() {
        PathBuf::from(&game.folder)
    } else {
        target
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."))
    };

    let args = tokenize_args(&game.args);
    let mut cmd = command_for(target);
    cmd.current_dir(&dir).args(&args);
    let child = cmd.spawn().map_err(|e| format!("Launch failed: {e}"))?;
    let image = normalized_track_image(game);
    Ok((
        track_child(
            Some(child),
            image.clone(),
            SCRIPT_APPEAR_GRACE,
            cancel_watch,
            on_exit,
            || {},
        ),
        image,
    ))
}

fn launch_segatools(
    game: &GameEntry,
    server: &ServerProfile,
    cancel_watch: Arc<AtomicBool>,
    on_exit: impl FnOnce(ExitInfo) + Send + 'static,
) -> Result<(u32, Option<String>), String> {
    let folder = Path::new(&game.folder);
    if game.folder.trim().is_empty() || !folder.is_dir() {
        return Err(format!("Game folder not found: {}", game.folder));
    }
    if game.exe.trim().is_empty() {
        return Err("No start script set — edit this game to choose a .bat file".into());
    }
    let target = {
        let p = Path::new(&game.exe);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            folder.join(p)
        }
    };
    if !target.exists() {
        return Err(format!("Not found: {}", target.display()));
    }
    if !server.url.trim().is_empty() {
        crate::segatools::apply_server(folder, &server.url, &server.keychip)?;
    }

    let child = command_for(&target)
        .current_dir(folder)
        .spawn()
        .map_err(|e| format!("Launch failed: {e}"))?;
    let image = normalized_track_image(game);
    Ok((
        track_child(
            Some(child),
            image.clone(),
            SCRIPT_APPEAR_GRACE,
            cancel_watch,
            on_exit,
            || {},
        ),
        image,
    ))
}

fn launch_steam(
    game: &GameEntry,
    cancel_watch: Arc<AtomicBool>,
    on_exit: impl FnOnce(ExitInfo) + Send + 'static,
) -> Result<(u32, Option<String>), String> {
    // `None` where the hand-off is reaped by steam.rs: an opener (xdg-open)
    // may stay up as long as what it opened, which isn't the game's lifetime.
    let child = crate::steam::launch(game.steam_appid)?;
    let image = normalized_track_image(game);
    Ok((
        track_child(
            child,
            image.clone(),
            STEAM_APPEAR_GRACE,
            cancel_watch,
            on_exit,
            || {},
        ),
        image,
    ))
}

fn safe_relative_exe(exe: &str) -> Result<&Path, String> {
    let p = Path::new(exe.trim());
    let mut comps = p.components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(p),
        _ => Err(format!("Invalid executable name: {exe}")),
    }
}

#[cfg(windows)]
pub(crate) fn system32_exe(rel: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|r| PathBuf::from(r).join("System32").join(rel))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(rel))
}

#[cfg(windows)]
fn command_for(target: &Path) -> Command {
    let ext = target
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        // Invoke .bat/.cmd directly so Rust std applies safe batch argument escaping
        // (avoiding `cmd /c` metacharacter injection on paths with `&`, `|`, `^`, etc.).
        Some("bat") | Some("cmd") => Command::new(target),
        Some("ps1") => {
            let mut c = Command::new(system32_exe(r"WindowsPowerShell\v1.0\powershell.exe"));
            c.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(target);
            c
        }
        _ => Command::new(target),
    }
}

fn normalized_track_image(game: &GameEntry) -> Option<String> {
    let t = game.track_image.trim();
    if t.is_empty() || t.chars().any(|c| c == '*' || c == '?' || c.is_control()) {
        return None;
    }
    Path::new(t)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.chars().any(|c| c == '*' || c == '?' || c.is_control()))
        .map(str::to_owned)
}

const SCRIPT_APPEAR_GRACE: Duration = Duration::from_secs(20);
const STEAM_APPEAR_GRACE: Duration = Duration::from_secs(180);

/// Wait for `child` (if any) and then, with a track image, for that image to
/// appear and exit. Returns the child's pid, or 0 without one.
fn track_child(
    child: Option<Child>,
    image: Option<String>,
    appear_grace: Duration,
    cancel: Arc<AtomicBool>,
    on_exit: impl FnOnce(ExitInfo) + Send + 'static,
    on_elevated: impl FnOnce() + Send + 'static,
) -> u32 {
    let pid = child.as_ref().map_or(0, Child::id);
    std::thread::spawn(move || {
        let code = child.and_then(|mut c| c.wait().ok().and_then(|s| s.code()));
        let mut via_image_watch = false;
        if let Some(name) = image {
            let deadline = std::time::Instant::now() + appear_grace;
            let mut alive = !cancel.load(Ordering::Relaxed) && find_image_pid(&name).is_some();
            while !alive && !cancel.load(Ordering::Relaxed) && std::time::Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(250));
                alive = !cancel.load(Ordering::Relaxed) && find_image_pid(&name).is_some();
            }
            if alive {
                via_image_watch = true;
                on_elevated();
                // Block on the process handle instead of rescanning the full process
                // list every 1.5 s for the whole session.
                while let Some(pid) = find_image_pid(&name) {
                    // Falls through without blocking if no handle could be opened
                    // (already gone, or an elevated process denied SYNCHRONIZE).
                    let _ = wait_pid_exit(pid);
                    // Grace before the rescan: chained scripts can relaunch the next
                    // process under the same image, and the old 1.5 s scan cadence
                    // tolerated that gap — an instant rescan would call the session
                    // over too early.
                    std::thread::sleep(Duration::from_millis(1500));
                }
            }
        }
        let info = if via_image_watch {
            ExitInfo {
                code: None,
                via_image_watch: true,
            }
        } else {
            ExitInfo {
                code,
                via_image_watch: false,
            }
        };
        on_exit(info);
    });
    pid
}

#[cfg(windows)]
fn find_image_pid(name: &str) -> Option<u32> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    // SAFETY: The snapshot handle is checked, used only here, and closed
    // exactly once. PROCESSENTRY32W is plain data with dwSize set as the API
    // requires, written only by the borrowed calls, and szExeFile is read only
    // up to its NUL or its fixed length.
    unsafe {
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snap == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
        let mut found = None;
        if Process32FirstW(snap, &mut entry) != 0 {
            loop {
                let len = entry
                    .szExeFile
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(entry.szExeFile.len());
                let exe = String::from_utf16_lossy(&entry.szExeFile[..len]);
                if exe.eq_ignore_ascii_case(name) {
                    found = Some(entry.th32ProcessID);
                    break;
                }
                if Process32NextW(snap, &mut entry) == 0 {
                    break;
                }
            }
        }
        CloseHandle(snap);
        found
    }
}

/// Blocks until the process exits. Returns false if no waitable handle could be
/// opened (process already gone, or SYNCHRONIZE denied) — the caller falls back
/// to rescanning.
fn wait_pid_exit(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
    };
    // SAFETY: OpenProcess returns a handle we own, or null (checked); it is
    // waited on and then closed exactly once.
    unsafe {
        let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if h.is_null() {
            return false;
        }
        WaitForSingleObject(h, INFINITE);
        CloseHandle(h);
        true
    }
}

pub fn is_elevated() -> bool {
    marquee_asio_admin::reg::is_elevated()
}

pub fn stop(pid: u32, image: Option<&str>) -> Result<(), String> {
    let by_pid = taskkill(&["/PID", &pid.to_string(), "/T", "/F"]);
    if by_pid.is_ok() {
        return by_pid;
    }
    match image {
        Some(name) => taskkill(&["/IM", name, "/T", "/F"])
            .map_err(|e| format!("{e} (the game may be running elevated — close it directly)")),
        None => by_pid,
    }
}

fn taskkill(args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(system32_exe("taskkill.exe"));
    cmd.args(args);
    no_console(&mut cmd);
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Keep a housekeeping console tool (taskkill, reg, a `cmd /c start`
/// hand-off) from opening a console window: the launcher has none of its own
/// to share in a release build. Not for games themselves, whose console (a
/// .bat, spice2x's log window) is theirs to show.
#[cfg(windows)]
pub(crate) fn no_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn srv(url: &str, pcbid: &str) -> ServerProfile {
        ServerProfile {
            name: "T".into(),
            url: url.into(),
            pcbid: pcbid.into(),
            segatools: false,
            keychip: String::new(),
            ..ServerProfile::default()
        }
    }

    #[test]
    fn segatools_ini_patch_before_launch() {
        let dir = std::env::temp_dir().join(format!(
            "mq_launch_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("segatools.ini"), "[dns]\ndefault = old.host\n").unwrap();
        crate::segatools::apply_server(&dir, "http://cabinet.example:80/", "KEY123").unwrap();
        let text = std::fs::read_to_string(dir.join("segatools.ini")).unwrap();
        assert!(text.contains("cabinet.example"));
        assert!(text.contains("KEY123") || text.contains("[keychip]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tokenize_handles_quotes_and_flags() {
        assert_eq!(
            tokenize("-sdvxasio \"Voicemeeter Virtual ASIO\""),
            vec!["-sdvxasio", "Voicemeeter Virtual ASIO"]
        );
        assert_eq!(
            tokenize("-windowpos -230,2560"),
            vec!["-windowpos", "-230,2560"]
        );
        assert!(tokenize("   ").is_empty());
    }

    #[test]
    fn tokenize_args_handles_generic_flags_and_lines() {
        let lines = vec![
            "--launch-product=league_of_legends --launch-patchline=live".to_string(),
            "".to_string(),
            "-p \"My Profile\"".to_string(),
            "-url https://example.test".to_string(),
        ];
        assert_eq!(
            tokenize_args(&lines),
            vec![
                "--launch-product=league_of_legends",
                "--launch-patchline=live",
                "-p",
                "My Profile",
                "-url",
                "https://example.test",
            ]
        );
    }

    #[test]
    fn launch_generic_passes_args_to_process() {
        let dir = std::env::temp_dir().join(format!(
            "mq_generic_args_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let out_file = dir.join("args.txt");

        let script = {
            let p = dir.join("echo_args.cmd");
            std::fs::write(
                &p,
                "@echo off\r\necho %~1>%~dp0args.txt\r\necho %~2>>%~dp0args.txt\r\necho %~3>>%~dp0args.txt\r\n",
            )
            .unwrap();
            p
        };

        let game = GameEntry {
            generic: true,
            exe: script.to_string_lossy().into_owned(),
            args: vec![
                "--launch-product=league_of_legends --launch-patchline=live".into(),
                "\"My Profile\"".into(),
            ],
            ..Default::default()
        };

        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let res = launch_game(
            &game,
            &ServerProfile::default(),
            false,
            cancel,
            move |info| {
                let _ = tx.send(info.code);
            },
            || {},
        );
        assert!(res.is_ok(), "launch_generic failed: {res:?}");
        let code = rx
            .recv_timeout(Duration::from_secs(10))
            .expect("generic script should exit promptly");
        assert_eq!(code, Some(0));

        let got = std::fs::read_to_string(&out_file).expect("script wrote args.txt");
        let lines: Vec<&str> = got.lines().map(str::trim).collect();
        assert_eq!(
            lines,
            vec![
                "--launch-product=league_of_legends",
                "--launch-patchline=live",
                "My Profile",
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn compose_appends_server_and_strips_stale() {
        let args = vec![
            "-k mikado.dll".to_string(),
            "-url http://stale/old".to_string(),
        ];
        let out = compose_args(&args, &srv("http://live/init", "ABC123"), false);
        assert_eq!(
            out,
            vec![
                "-k",
                "mikado.dll",
                "-url",
                "http://live/init",
                "-p",
                "ABC123"
            ]
        );
    }

    #[test]
    fn compose_omits_pcbid_when_blank_and_adds_cfg() {
        let out = compose_args(&["-w".into()], &srv("http://live/init", "  "), true);
        assert_eq!(out, vec!["-w", "-url", "http://live/init", "-cfg"]);
    }

    #[test]
    fn safe_relative_exe_and_track_image_reject_traversal_and_wildcards() {
        assert!(safe_relative_exe("spice64.exe").is_ok());
        assert!(safe_relative_exe("../evil.exe").is_err());
        assert!(safe_relative_exe("sub/spice64.exe").is_err());
        assert!(safe_relative_exe("").is_err());

        let mut g = GameEntry {
            track_image: "game.exe".into(),
            ..Default::default()
        };
        assert_eq!(normalized_track_image(&g).as_deref(), Some("game.exe"));
        g.track_image = "*".into();
        assert_eq!(normalized_track_image(&g), None);
        g.track_image = "game?.exe".into();
        assert_eq!(normalized_track_image(&g), None);
    }
}
