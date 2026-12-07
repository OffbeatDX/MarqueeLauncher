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

pub fn compose_args(
    game_args: &[String],
    server: &ServerProfile,
    config_mode: bool,
) -> Vec<String> {
    let tokens: Vec<String> = game_args.iter().flat_map(|l| tokenize(l)).collect();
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

    let mut cmd = command_for(target);
    cmd.current_dir(&dir);
    // Its own process group, so Stop can signal the game and everything it
    // started (a launcher script's children) in one go.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let child = cmd.spawn().map_err(|e| spawn_error(target, &e))?;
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

/// A spawn failure as the user should read it. On Unix a program without its
/// executable bit is the common case, and has a one-line fix.
fn spawn_error(target: &Path, e: &std::io::Error) -> String {
    #[cfg(unix)]
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        return format!(
            "Launch failed: {} isn't executable. Run `chmod +x` on it, then try again.",
            target.display()
        );
    }
    let _ = target;
    format!("Launch failed: {e}")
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

/// A `.sh` without its executable bit runs through `sh`; anything else is
/// executed as it is (its shebang or ELF header decides the rest).
#[cfg(unix)]
fn command_for(target: &Path) -> Command {
    use std::os::unix::fs::PermissionsExt;
    let is_sh = target
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("sh"));
    let executable = std::fs::metadata(target).is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
    if is_sh && !executable {
        let mut c = Command::new("sh");
        c.arg(target);
        c
    } else {
        Command::new(target)
    }
}

#[cfg(not(any(windows, unix)))]
fn command_for(target: &Path) -> Command {
    Command::new(target)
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

#[cfg(target_os = "linux")]
fn find_image_pid(name: &str) -> Option<u32> {
    find_image_pids(name).into_iter().next()
}

/// Every process (but this one) whose image is `name`, by walking `/proc`.
/// Processes we can't inspect (another user's) are skipped, and zombies,
/// which have exited and only wait for their parent, don't count.
#[cfg(target_os = "linux")]
fn find_image_pids(name: &str) -> Vec<u32> {
    let me = std::process::id();
    let Ok(rd) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut out: Vec<u32> = rd
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse::<u32>().ok())
        .filter(|&pid| pid != me)
        .filter(|&pid| {
            let dir = PathBuf::from(format!("/proc/{pid}"));
            let comm = std::fs::read(dir.join("comm")).unwrap_or_default();
            let exe = std::fs::read_link(dir.join("exe")).ok();
            let cmdline = std::fs::read(dir.join("cmdline")).unwrap_or_default();
            image_matches(name, &comm, exe.as_deref(), &cmdline) && !proc_is_zombie(pid)
        })
        .collect();
    out.sort_unstable();
    out
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn find_image_pid(_name: &str) -> Option<u32> {
    None
}

/// `/proc/<pid>/stat`'s state is `Z` (or `X`): exited, only waiting to be
/// reaped.
#[cfg(target_os = "linux")]
fn proc_is_zombie(pid: u32) -> bool {
    std::fs::read(format!("/proc/{pid}/stat")).is_ok_and(|stat| stat_is_zombie(&stat))
}

/// The state field follows the command name's *last* closing parenthesis
/// (the name itself may contain any bytes, parentheses included).
#[cfg(any(target_os = "linux", test))]
fn stat_is_zombie(stat: &[u8]) -> bool {
    let Some(close) = stat.iter().rposition(|&b| b == b')') else {
        return false;
    };
    stat[close + 1..]
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .is_some_and(|&b| b == b'Z' || b == b'X')
}

/// Whether a process is `name`, from what `/proc` shows of it: `comm`
/// (truncated by the kernel to 15 bytes, so only a whole match counts), the
/// basename of `exe` (whose link gains " (deleted)" once its file is
/// replaced, as a game update does), and the basename of argv[0] from the
/// NUL-separated `cmdline`. Exact, or ignoring ASCII case, as a track image
/// typed on Windows might be. Pure, so it is tested on every platform.
#[cfg(any(target_os = "linux", test))]
fn image_matches(name: &str, comm: &[u8], exe: Option<&Path>, cmdline: &[u8]) -> bool {
    let want = name.rsplit(['/', '\\']).next().unwrap_or_default();
    if want.is_empty() {
        return false;
    }
    let same = |got: &str| !got.is_empty() && (got == want || got.eq_ignore_ascii_case(want));
    let base = |s: &str| s.rsplit('/').next().unwrap_or_default().to_owned();

    let comm = String::from_utf8_lossy(comm);
    if same(comm.trim_end_matches('\n')) {
        return true;
    }
    if let Some(exe) = exe {
        let exe = exe.to_string_lossy();
        if same(&base(exe.strip_suffix(" (deleted)").unwrap_or(&exe))) {
            return true;
        }
    }
    let argv0 = cmdline.split(|&b| b == 0).next().unwrap_or_default();
    same(&base(&String::from_utf8_lossy(argv0)))
}

/// Blocks until the process exits. Returns false if no waitable handle could be
/// opened (process already gone, or SYNCHRONIZE denied) — the caller falls back
/// to rescanning.
#[cfg(windows)]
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

/// Polls rather than blocks: a process that isn't our child has no handle to
/// wait on. EPERM (another user's process) still means it exists.
#[cfg(unix)]
fn wait_pid_exit(pid: u32) -> bool {
    let Ok(p) = libc::pid_t::try_from(pid) else {
        return false;
    };
    if p <= 0 {
        return false;
    }
    while pid_alive(p) {
        #[cfg(target_os = "linux")]
        if proc_is_zombie(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    true
}

/// Signal 0 checks existence without delivering anything.
#[cfg(unix)]
fn pid_alive(pid: libc::pid_t) -> bool {
    // SAFETY: kill with signal 0 only checks that pid exists and may be
    // signalled; nothing is sent and no memory is involved.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(any(windows, unix)))]
fn wait_pid_exit(_pid: u32) -> bool {
    false
}

pub fn is_elevated() -> bool {
    marquee_asio_admin::reg::is_elevated()
}

#[cfg(windows)]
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

/// SIGTERM the game's process group (and the process itself, for one that
/// didn't get a group of its own), give it a moment to exit, then SIGKILL
/// what's left. A tracked image is found through `/proc` and stopped the
/// same way.
#[cfg(unix)]
pub fn stop(pid: u32, image: Option<&str>) -> Result<(), String> {
    let mut stopped = false;
    let mut denied = false;
    let mut end = |p: u32| match terminate(p) {
        Signalled::Yes => stopped = true,
        Signalled::Denied => denied = true,
        Signalled::Gone => {}
    };
    if pid != 0 {
        end(pid);
    }
    #[cfg(target_os = "linux")]
    if let Some(name) = image.map(str::trim).filter(|n| !n.is_empty()) {
        for p in find_image_pids(name) {
            end(p);
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = image;
    if stopped {
        Ok(())
    } else if denied {
        Err("Not allowed to stop the game (it runs as another user) — close it directly.".into())
    } else {
        Err("The game isn't running.".into())
    }
}

#[cfg(unix)]
enum Signalled {
    Yes,
    /// Already exited (or never a valid target).
    Gone,
    /// It exists, but we may not signal it.
    Denied,
}

#[cfg(unix)]
fn terminate(pid: u32) -> Signalled {
    let Ok(p) = libc::pid_t::try_from(pid) else {
        return Signalled::Gone;
    };
    // Never 0 or 1 (as groups: ours, and every process we may signal), and
    // never ourselves.
    if p <= 1 || pid == std::process::id() {
        return Signalled::Gone;
    }
    let send = |sig: libc::c_int| -> Signalled {
        // SAFETY: kill takes plain values. -p addresses the process group
        // that p leads, if there is one (p > 1, so it is never our own group
        // or "every process"); a missing group just fails with ESRCH.
        let group = unsafe { libc::kill(-p, sig) } == 0;
        // SAFETY: As above, for the single process p.
        let single = unsafe { libc::kill(p, sig) } == 0;
        let err = std::io::Error::last_os_error().raw_os_error();
        if group || single {
            Signalled::Yes
        } else if err == Some(libc::EPERM) {
            Signalled::Denied
        } else {
            Signalled::Gone
        }
    };
    match send(libc::SIGTERM) {
        Signalled::Yes => {}
        other => return other,
    }
    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    while pid_alive(p) && std::time::Instant::now() < deadline {
        #[cfg(target_os = "linux")]
        if proc_is_zombie(pid) {
            return Signalled::Yes;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if pid_alive(p) {
        let _ = send(libc::SIGKILL);
    }
    Signalled::Yes
}

#[cfg(not(any(windows, unix)))]
pub fn stop(_pid: u32, _image: Option<&str>) -> Result<(), String> {
    Err("Stopping games isn't supported on this platform.".into())
}

#[cfg(windows)]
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
    fn image_matches_comm_exe_or_argv0() {
        let none: &[u8] = b"";
        assert!(image_matches("hl2_linux", b"hl2_linux\n", None, none));
        // comm stops at 15 bytes: a long name is found through exe or argv[0].
        let long = "GameWithLongName.x86_64";
        assert!(!image_matches(long, b"GameWithLongNam\n", None, none));
        assert!(image_matches(
            long,
            b"GameWithLongNam\n",
            Some(Path::new("/games/x/GameWithLongName.x86_64")),
            none
        ));
        assert!(image_matches(
            long,
            b"GameWithLongNam\n",
            None,
            b"/games/x/GameWithLongName.x86_64\0--fullscreen\0"
        ));
        // A binary replaced by an update keeps running under " (deleted)".
        assert!(image_matches(
            "game",
            b"",
            Some(Path::new("/opt/game/game (deleted)")),
            none
        ));
        // Case-insensitive fallback, and a path given as the image.
        assert!(image_matches("Game.EXE", b"game.exe\n", None, none));
        assert!(image_matches("/opt/game/game", b"game\n", None, none));
        // No partial matches.
        assert!(!image_matches("game", b"gamescope\n", None, b"gamescope\0"));
        assert!(!image_matches("", b"\n", None, none));
        assert!(!image_matches("game", b"", None, b"\0"));
    }

    #[test]
    fn stat_state_is_read_after_the_name() {
        assert!(stat_is_zombie(b"1234 (game) Z 1 1234"));
        assert!(!stat_is_zombie(b"1234 (game) S 1 1234"));
        // A name with ") Z" in it doesn't fool it.
        assert!(!stat_is_zombie(b"1234 (a) Z (b) R 1 1234"));
        assert!(!stat_is_zombie(b"garbage"));
    }

    #[cfg(unix)]
    #[test]
    fn stop_ends_the_whole_process_group() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & sleep 30"]);
        std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
        let mut child = cmd.spawn().unwrap();
        let pid = child.id();
        stop(pid, None).unwrap();
        child.wait().unwrap();
        // The backgrounded sleep was in the group too (allow its new parent
        // a moment to reap it).
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let group_left = || {
            // SAFETY: kill with signal 0 on a group only checks existence.
            unsafe { libc::kill(-(pid as libc::pid_t), 0) == 0 }
        };
        while group_left() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!group_left());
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
