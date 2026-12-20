use crate::config::{GameEntry, ServerProfile};
#[cfg(windows)]
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
#[cfg(windows)]
use windows_sys::Win32::System::Diagnostics::ToolHelp::PROCESSENTRY32W;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{
    GetExitCodeProcess, GetProcessId, GetProcessTimes, OpenProcess, QueryFullProcessImageNameW,
    TerminateProcess, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE,
};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux::{command_for, watch};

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
        // On Linux the local server and a remote server profile are mutually exclusive.
        if cfg!(target_os = "linux") && tokens[i] == "-ea" {
            i += 1;
            continue;
        }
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
    if cfg!(target_os = "linux") && server.url.is_empty() {
        args.push("-ea".into());
    } else {
        args.push("-url".into());
        args.push(server.url.clone());
    }
    if !server.pcbid.trim().is_empty() {
        args.push("-p".into());
        args.push(server.pcbid.clone());
    }
    if config_mode {
        args.push("-cfg".into());
    }
    args
}

/// The driver would silently use an old game's settings on a failed handoff.
pub fn write_asio_config(
    asio: &marquee_asio_shared::AsioSettings,
    game: &GameEntry,
) -> Result<(), String> {
    let id = game.id.to_string();
    let cfg = asio.to_config(Some((&id, &game.name)));
    let path = marquee_asio_shared::config_path();
    marquee_asio_shared::atomic_write_json(&path, &cfg).map_err(|e| {
        format!(
            "Couldn't write Marquee ASIO settings to {}: {e}",
            path.display()
        )
    })
}

/// Freeze all inputs before the first asynchronous step, including an optional
/// update. Artwork and favorites can change independently of this launch.
#[derive(Clone)]
pub struct Request {
    pub game: GameEntry,
    pub server: ServerProfile,
    pub config_mode: bool,
    pub libraries: Vec<String>,
}

impl Request {
    pub fn matches(&self, game: &GameEntry, server: &ServerProfile, libraries: &[String]) -> bool {
        let g = &self.game;
        g.id == game.id
            && g.name == game.name
            && g.folder == game.folder
            && g.exe == game.exe
            && g.args == game.args
            && g.generic == game.generic
            && g.segatools == game.segatools
            && g.steam_appid == game.steam_appid
            && g.track_image == game.track_image
            && g.screen_rotation == game.screen_rotation
            && g.touch_main == game.touch_main
            && g.auto_update == game.auto_update
            && g.server_id == game.server_id
            && self.server.id == server.id
            && self.server.segatools == server.segatools
            && self.server.url == server.url
            && self.server.pcbid == server.pcbid
            && self.server.keychip == server.keychip
            && self.libraries == libraries
    }

    /// No filesystem access. Run before downloading updates or touching a game.
    pub fn validate(&self) -> Result<(), String> {
        let game = &self.game;
        if self.config_mode && !game.is_spice() {
            return Err("Only spice2x games have a configuration window.".into());
        }
        if !game.is_spice()
            && !game.track_image.trim().is_empty()
            && normalized_track_image(game).is_none()
        {
            return Err(
                "Edit Game and set Game process to an executable name without wildcards.".into(),
            );
        }
        if game.generic || (!game.is_spice() && !game.segatools) {
            return Ok(());
        }
        let server = &self.server;
        if game.is_spice() {
            let local = cfg!(target_os = "linux")
                && game.server_id.is_none()
                && server.id.is_nil()
                && server.url.is_empty()
                && server.pcbid.is_empty()
                && !server.segatools;
            if !local
                && (server.id.is_nil() || game.server_id != Some(server.id) || server.segatools)
            {
                return Err(
                    "Select a spice2x server with a valid service URL in Edit Game.".into(),
                );
            }
            if !local {
                server.validate_connection()?;
            }
            safe_relative_exe(&game.exe)?;
        } else if game.server_id.is_some() || !server.url.is_empty() {
            // With no selection, leave the game's existing INI alone.
            if server.id.is_nil() || game.server_id != Some(server.id) || !server.segatools {
                return Err("Select a compatible segatools server in Edit Game.".into());
            }
            crate::segatools::validate_server(&server.url, &server.keychip)?;
        }
        if game.folder.trim().is_empty() {
            return Err("Select a game folder in Edit Game.".into());
        }
        Ok(())
    }
}

/// Only a successful preflight can supply a command and its tracking plan.
pub struct Preflight {
    request: Request,
    command: Option<Command>,
    search: Search,
}

impl Preflight {
    pub fn game(&self) -> &GameEntry {
        &self.request.game
    }

    /// Begin only after the UI has accepted the plan. A cancelled preflight
    /// or a trip to the configurator must leave the desktop alone.
    pub fn rotate_for_launch(&self) -> Result<Option<crate::display::Rotation>, String> {
        let Some(deg) = self.game().screen_rotation else {
            return Ok(None);
        };
        if self.request.config_mode || !crate::platform::has_rotation() {
            return Ok(None);
        }
        #[cfg(target_os = "linux")]
        if let Search::Spice(exe) = &self.search {
            if linux::host_rotates(exe, self.game()) {
                return Ok(None);
            }
        }
        crate::display::Rotation::begin(deg)
    }
}

struct SteamPlan {
    appid: u32,
    image: Option<String>,
    root: PathBuf,
    paths: Vec<PathBuf>,
}

pub fn preflight(request: Request, cancelled: &AtomicBool) -> Result<Preflight, String> {
    request.validate()?;
    let game = &request.game;
    let check = || {
        if cancelled.load(Ordering::Acquire) {
            Err("Launch cancelled".to_string())
        } else {
            Ok(())
        }
    };
    check()?;
    let (command, search) = if game.generic {
        prepare_generic(game)?
    } else if game.segatools {
        prepare_segatools(game)?
    } else if game.steam_appid != 0 {
        let appid = game.steam_appid;
        let image = normalized_track_image(game);
        let (root, paths) =
            crate::steam::tracking_paths(appid, &request.libraries, image.as_deref())?;
        (
            None,
            Search::Steam(SteamPlan {
                appid,
                image,
                root,
                paths,
            }),
        )
    } else {
        let folder = Path::new(&game.folder);
        if !folder.is_dir() {
            return Err(format!("Game folder not found: {}", game.folder));
        }
        check()?;
        let exe = folder.join(safe_relative_exe(&game.exe)?);
        #[cfg(target_os = "linux")]
        let exe = linux::spice_program(exe);
        if !exe.is_file() {
            return Err(format!("{} not found in {}", game.exe, game.folder));
        }
        #[cfg(windows)]
        let mut cmd = Command::new(&exe);
        #[cfg(target_os = "linux")]
        let mut cmd = command_for(&exe);
        let args = compose_args(&game.args, &request.server, request.config_mode);
        #[cfg(target_os = "linux")]
        let args = if !request.config_mode && linux::host_rotates(&exe, game) {
            linux::with_rotation(args, game.screen_rotation)?
        } else {
            args
        };
        cmd.current_dir(folder).args(args);
        (Some(cmd), Search::Spice(exe))
    };
    check()?;
    Ok(Preflight {
        request,
        command,
        search,
    })
}

pub fn launch_game(
    game: &GameEntry,
    server: &ServerProfile,
    config_mode: bool,
    steam_libraries: &[String],
) -> Result<Launch, String> {
    let request = Request {
        game: game.clone(),
        server: server.clone(),
        config_mode,
        libraries: steam_libraries.to_vec(),
    };
    let plan = preflight(request, &AtomicBool::new(false))?;
    launch_prepared(game, server, config_mode, steam_libraries, plan)
}

pub fn launch_prepared(
    game: &GameEntry,
    server: &ServerProfile,
    config_mode: bool,
    steam_libraries: &[String],
    plan: Preflight,
) -> Result<Launch, String> {
    launch_notifying(game, server, config_mode, steam_libraries, plan, || {})
}

/// Wake the UI after the event is in the queue. The receiver still owns all
/// ordering, including when a process exits before launch returns.
struct EventSender {
    tx: mpsc::Sender<LaunchEvent>,
    wake: Box<dyn Fn() + Send>,
}

fn event_channel(wake: impl Fn() + Send + 'static) -> (EventSender, mpsc::Receiver<LaunchEvent>) {
    let (tx, rx) = mpsc::channel();
    (
        EventSender {
            tx,
            wake: Box::new(wake),
        },
        rx,
    )
}

impl EventSender {
    fn send(&self, event: LaunchEvent) -> Result<(), mpsc::SendError<LaunchEvent>> {
        self.tx.send(event)?;
        (self.wake)();
        Ok(())
    }
}

pub fn launch_notifying(
    game: &GameEntry,
    server: &ServerProfile,
    config_mode: bool,
    steam_libraries: &[String],
    plan: Preflight,
    wake: impl Fn() + Send + 'static,
) -> Result<Launch, String> {
    if config_mode != plan.request.config_mode
        || !plan.request.matches(game, server, steam_libraries)
    {
        return Err("Launch settings changed. Please launch again.".into());
    }
    plan.request.validate()?;
    // Reserve the watcher before starting anything. If thread creation fails
    // the UI can roll back launch preparation without leaving an untracked game.
    let (begin, pending) = mpsc::channel();
    let (stop, commands) = mpsc::channel();
    let (events, receiver) = event_channel(wake);
    std::thread::Builder::new()
        .name("game-watcher".into())
        .spawn(move || {
            if let Ok((child, search)) = pending.recv() {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    watch(child, search, &commands, &events)
                }))
                .unwrap_or_else(|_| Err("Game watcher stopped unexpectedly".into()));
                let _ = events.send(LaunchEvent::Exited(result));
            }
        })
        .map_err(|e| format!("Could not start game watcher: {e}"))?;

    if game.segatools && game.server_id.is_some() {
        crate::segatools::apply_server(Path::new(&game.folder), &server.url, &server.keychip)?;
    }
    let search = plan.search;
    #[cfg(target_os = "linux")]
    let previous = linux::snapshot(&search);
    let child = match (plan.command, &search) {
        (None, Search::Steam(steam)) => crate::steam::launch(steam.appid)?,
        (Some(mut cmd), _) => cmd.spawn().map_err(|e| format!("Launch failed: {e}"))?,
        _ => return Err("Missing launch command".into()),
    };

    #[cfg(target_os = "linux")]
    let child = (child, previous);
    let waiting = matches!(search, Search::Steam(_) | Search::Script { .. });
    begin
        .send((child, search))
        .map_err(|_| "Game watcher stopped before tracking started")?;
    Ok(Launch {
        waiting,
        stop,
        events: receiver,
    })
}

fn prepare_generic(game: &GameEntry) -> Result<(Option<Command>, Search), String> {
    if game.exe.trim().is_empty() {
        return Err("No program set — edit this game to choose one".into());
    }
    let target = Path::new(&game.exe);
    if !target.is_file() {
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
    Ok((Some(cmd), Search::script(game, &dir)))
}

fn prepare_segatools(game: &GameEntry) -> Result<(Option<Command>, Search), String> {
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
    if !target.is_file() {
        return Err(format!("Not found: {}", target.display()));
    }

    let mut cmd = command_for(&target);
    cmd.current_dir(folder);
    Ok((Some(cmd), Search::script(game, folder)))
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

/// The worker is the sole owner of every process handle. Requests are scoped
/// to this launch and are serialized with handoff and exit on that worker.
pub struct Launch {
    pub waiting: bool,
    pub stop: mpsc::Sender<Stop>,
    pub events: mpsc::Receiver<LaunchEvent>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    CancelWait,
    Terminate,
}

pub enum LaunchEvent {
    Started(Instant),
    /// Pause and resume the existing play clock across Steam handoffs.
    Handoff(Duration),
    Resumed(Instant),
    CanStop(bool),
    StopFailed(String),
    Exited(Result<ExitInfo, String>),
}

#[derive(Debug)]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub via_image_watch: bool,
    pub played: Duration,
    pub stopped: bool,
    pub cancelled: bool,
}

enum Search {
    Direct,
    Spice(PathBuf),
    Script { dir: PathBuf, image: String },
    Steam(SteamPlan),
}

impl Search {
    fn script(game: &GameEntry, dir: &Path) -> Self {
        match normalized_track_image(game) {
            Some(image) => Self::Script {
                dir: dir.into(),
                image,
            },
            None => Self::Direct,
        }
    }
}

#[cfg(windows)]
struct Process {
    handle: OwnedHandle,
    can_stop: bool,
}

#[cfg(windows)]
impl Process {
    fn pid(&self) -> u32 {
        // SAFETY: The worker holds the queryable process handle throughout.
        unsafe { GetProcessId(self.handle.as_raw_handle()) }
    }

    fn exited(&self, timeout_ms: u32) -> Result<bool, String> {
        use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
        // SAFETY: The worker owns a synchronizable process handle for the entire call.
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), timeout_ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(std::io::Error::last_os_error().to_string()),
        }
    }

    fn terminate(&self) -> Result<(), String> {
        if !self.can_stop {
            return Err("Close the game directly. This process can only be tracked.".into());
        }
        // SAFETY: Always the same handle we spawned or verified. Never reopen
        // a numeric pid, including if the game exited between checks.
        if unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) } == 0 {
            let error = std::io::Error::last_os_error();
            // The process may have exited after the watcher's last check.
            if !self.exited(0)? {
                return Err(error.to_string());
            }
        }
        // Windows accepted the request. Confirmation is asynchronous and the
        // normal watcher loop retains this handle until it signals exit.
        Ok(())
    }

    fn code(&self) -> Option<i32> {
        let mut code = 0;
        // SAFETY: The handle remains live and the output points to a local DWORD.
        (unsafe { GetExitCodeProcess(self.handle.as_raw_handle(), &mut code) } != 0)
            .then_some(code as i32)
    }
}

#[cfg(windows)]
fn created(handle: &OwnedHandle) -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: Four independent FILETIME outputs and an owned process handle.
    if unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut start,
            &mut end,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return None;
    }
    Some((u64::from(start.dwHighDateTime) << 32) | u64::from(start.dwLowDateTime))
}

#[cfg(windows)]
fn image_path(handle: &OwnedHandle) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    let mut buffer = vec![0u16; 32_768];
    let mut len = buffer.len() as u32;
    // SAFETY: len supplies the writable capacity in UTF-16 code units.
    if unsafe {
        QueryFullProcessImageNameW(handle.as_raw_handle(), 0, buffer.as_mut_ptr(), &mut len)
    } == 0
    {
        return None;
    }
    PathBuf::from(std::ffi::OsString::from_wide(&buffer[..len as usize]))
        .canonicalize()
        .ok()
}

#[cfg(windows)]
struct Discovery {
    root: PathBuf,
    image: Option<String>,
    steam_paths: Option<Vec<PathBuf>>,
    exact: bool,
    since: u64,
}

#[cfg(windows)]
impl Discovery {
    fn matches(&self, path: &Path, created: u64) -> bool {
        if created < self.since {
            return false;
        }
        let Ok(rel) = path.strip_prefix(&self.root) else {
            return false;
        };
        let Some(name) = rel.file_name().and_then(|n| n.to_str()) else {
            return false;
        };
        if self.exact && rel.components().count() != 1 {
            return false;
        }
        if let Some(paths) = &self.steam_paths {
            paths.iter().any(|p| p == path)
        } else {
            self.image
                .as_ref()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        }
    }

    fn candidate(&self, entry: &PROCESSENTRY32W, source: Source<'_>) -> Option<(u8, Process)> {
        let pid = entry.th32ProcessID;
        let parent = match source {
            Source::Steam => None,
            Source::Script(p) | Source::Successor(p) => Some(p),
        };
        let parent_pid = parent.map(Process::pid).filter(|&id| id != 0);
        let same = parent_pid == Some(pid);
        let possible_child = parent_pid == Some(entry.th32ParentProcessID);
        if matches!(source, Source::Successor(_)) && !possible_child {
            return None;
        }

        // A Stop command carries no process ID. Bind it to at most one
        // process per session. A successor can only ever be observed, even
        // when we can prove it is the original game's child.
        let request_stop = matches!(source, Source::Script(_)) && (same || possible_child);
        let access = PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        let open = |rights| {
            // SAFETY: Each successful open transfers one owned handle.
            let raw = unsafe { OpenProcess(rights, 0, pid) };
            // SAFETY: OpenProcess returns a new owned handle on success, null on failure.
            (!raw.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(raw) })
        };
        let (handle, writable) = if request_stop {
            match open(access | PROCESS_TERMINATE) {
                Some(handle) => (handle, true),
                None => (open(access)?, false),
            }
        } else {
            (open(access)?, false)
        };
        let start = created(&handle)?;
        if start < self.since {
            return None;
        }
        let path = image_path(&handle)?;
        if !self.matches(&path, start) {
            return None;
        }

        // The PID in the first snapshot could have been reused before
        // OpenProcess. Check again with both identities pinned, including
        // when the script has already exited. A parent PID alone might
        // refer to an older process that exited before our launch.
        let related = same
            || (possible_child
                && parent
                    .and_then(|p| created(&p.handle))
                    .is_some_and(|t| t < start)
                && parent_pid == snapshot_parent(pid));
        // A fast child can share a timestamp with its parent. Allow tracking
        // on this weaker evidence but never grant termination authority.
        let same_tick = possible_child
            && parent_pid == snapshot_parent(pid)
            && parent.and_then(|p| created(&p.handle)) == Some(start);
        if matches!(source, Source::Successor(_)) && !related && !same_tick {
            return None;
        }
        let name = path.file_name()?.to_str()?;
        let rank = if related {
            3
        } else if self
            .image
            .as_ref()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
        {
            2
        } else if name.to_ascii_lowercase().contains("-shipping") {
            1
        } else {
            0
        };
        let process = Process {
            handle,
            can_stop: writable && related,
        };
        (!process.exited(0).ok()?).then_some((rank, process))
    }

    fn find(&self, source: Source<'_>) -> Option<Process> {
        let mut best = None;
        let mut ambiguous = false;
        visit_processes(|entry| {
            let len = entry
                .szExeFile
                .iter()
                .position(|&v| v == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
            let relevant = match &self.steam_paths {
                Some(paths) => paths.iter().any(|p| {
                    p.file_name()
                        .is_some_and(|n| n.eq_ignore_ascii_case(std::ffi::OsStr::new(&name)))
                }),
                None => self
                    .image
                    .as_ref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(&name)),
            };
            if relevant {
                if let Some((rank, process)) = self.candidate(entry, source) {
                    if best.as_ref().is_none_or(|(old, _)| rank > *old) {
                        best = Some((rank, process));
                        ambiguous = false;
                    } else if best.as_ref().is_some_and(|(old, _)| *old == rank) {
                        ambiguous = true;
                    }
                }
            }
        });
        if ambiguous {
            None
        } else {
            best.map(|(_, p)| p)
        }
    }
}

#[derive(Clone, Copy)]
#[cfg(windows)]
enum Source<'a> {
    Steam,
    Script(&'a Process),
    Successor(&'a Process),
}

#[cfg(windows)]
fn snapshot_parent(pid: u32) -> Option<u32> {
    let mut parent = None;
    visit_processes(|entry| {
        if entry.th32ProcessID == pid {
            parent = Some(entry.th32ParentProcessID);
        }
    });
    parent
}

#[cfg(windows)]
fn visit_processes(mut visit: impl FnMut(&PROCESSENTRY32W)) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    // SAFETY: The snapshot is checked then owned until enumeration ends.
    // PROCESSENTRY32W is initialized with its required size.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if raw == INVALID_HANDLE_VALUE {
            return;
        }
        let snap = OwnedHandle::from_raw_handle(raw);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap.as_raw_handle(), &mut entry);
        while ok != 0 {
            visit(&entry);
            ok = Process32NextW(snap.as_raw_handle(), &mut entry);
        }
    }
}

#[cfg(windows)]
const POLL: Duration = Duration::from_millis(250);
#[cfg(windows)]
const SCRIPT_APPEAR_GRACE: Duration = Duration::from_secs(20);
#[cfg(windows)]
const STEAM_APPEAR_GRACE: Duration = Duration::from_secs(180);
#[cfg(windows)]
const STEAM_HANDOFF_GRACE: Duration = Duration::from_secs(5);

/// A Steam client can launch the second executable itself after the stub
/// exits. Only observe newer processes on the original verified path list.
/// Script and spice successors still require a pinned direct parent.
#[cfg(windows)]
fn steam_successor(discovery: &Discovery, previous: u64) -> Option<Discovery> {
    Some(Discovery {
        root: discovery.root.clone(),
        image: discovery.image.clone(),
        steam_paths: Some(discovery.steam_paths.clone()?),
        exact: false,
        since: discovery.since.max(previous.checked_add(1)?),
    })
}

#[cfg(windows)]
enum Handoff<T> {
    Found(T),
    TimedOut,
    Cancelled,
}

#[cfg(windows)]
fn wait_for_handoff<T>(
    mut find: impl FnMut() -> Option<T>,
    deadline: Instant,
    announced: bool,
    commands: &mpsc::Receiver<Stop>,
    events: &EventSender,
) -> Handoff<T> {
    while Instant::now() < deadline {
        let next = find();
        let delay = if next.is_some() {
            Duration::ZERO
        } else {
            POLL.min(deadline.saturating_duration_since(Instant::now()))
        };
        match commands.recv_timeout(delay) {
            Ok(Stop::CancelWait) if !announced => return Handoff::Cancelled,
            Ok(_) => {
                let _ = events.send(LaunchEvent::StopFailed(
                    "Close the game directly in Steam.".into(),
                ));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return Handoff::Cancelled,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if let Some(next) = next {
            return Handoff::Found(next);
        }
    }
    Handoff::TimedOut
}

#[cfg(windows)]
fn watch(
    child: Child,
    search: Search,
    commands: &mpsc::Receiver<Stop>,
    events: &EventSender,
) -> Result<ExitInfo, String> {
    let spawned = Instant::now();
    let child = Process {
        handle: child.into(),
        can_stop: true,
    };
    let steam = matches!(search, Search::Steam(_));
    let direct = matches!(search, Search::Direct | Search::Spice(_));
    let since = created(&child.handle);
    let discovery = match search {
        Search::Direct => None,
        Search::Spice(exe) => exe.canonicalize().ok().and_then(|path| {
            Some(Discovery {
                root: path.parent()?.to_owned(),
                image: Some(path.file_name()?.to_str()?.into()),
                steam_paths: None,
                exact: true,
                since: since?,
            })
        }),
        Search::Script { dir, image } => Some(Discovery {
            root: dir.canonicalize().map_err(|e| e.to_string())?,
            image: Some(image),
            steam_paths: None,
            exact: false,
            since: since.ok_or("Cannot verify when the launch script started")?,
        }),
        Search::Steam(plan) => Some(Discovery {
            root: plan.root,
            image: plan.image,
            steam_paths: Some(plan.paths),
            exact: false,
            since: since.ok_or("Cannot verify when the Steam request started")?,
        }),
    };
    let mut info = ExitInfo {
        code: None,
        via_image_watch: false,
        played: Duration::ZERO,
        stopped: false,
        cancelled: false,
    };
    let mut started = spawned;
    let mut announced = false;
    let mut active = if direct {
        child
    } else {
        // Retain the script handle even after exit. Its PID must remain
        // pinned until we finish verifying the initial game's parent.
        let source = if steam {
            Source::Steam
        } else {
            Source::Script(&child)
        };
        let deadline = spawned
            + if steam {
                STEAM_APPEAR_GRACE
            } else {
                SCRIPT_APPEAR_GRACE
            };
        let discovery = discovery.as_ref().ok_or("Missing game process search")?;
        loop {
            let found = discovery.find(source);
            // Give cancellation queued during discovery priority over Started.
            let delay = if found.is_some() {
                Duration::ZERO
            } else {
                POLL
            };
            match commands.recv_timeout(delay) {
                Ok(Stop::CancelWait) => {
                    info.cancelled = true;
                    return Ok(info);
                }
                Ok(Stop::Terminate) => {
                    let _ = events.send(LaunchEvent::StopFailed(
                        "Waiting for the game to start".into(),
                    ));
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(info),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if steam && child.exited(0)? && child.code().is_some_and(|code| code != 0) {
                return Err(
                    "Steam rejected the launch request. Check that Steam is installed.".into(),
                );
            }
            if let Some(process) = found {
                info.via_image_watch = true;
                started = Instant::now();
                break process;
            }
            if Instant::now() >= deadline {
                return Err(
                    "Game process not detected. Check the game process and installation folder."
                        .into(),
                );
            }
        }
    };
    let startup = started;
    loop {
        let exited = active.exited(0)?;
        // Let very short Steam bootstrappers hand off before counting a play.
        if !announced && (!steam || (!exited && started.elapsed() >= Duration::from_secs(2))) {
            announced = true;
            let _ = events.send(LaunchEvent::Started(started));
            let _ = events.send(LaunchEvent::CanStop(active.can_stop));
        }
        if exited {
            if announced {
                info.played += started.elapsed();
            }
            if info.stopped {
                return Ok(info);
            }
            // Bound the entire chain, even for repeatedly restarting stubs.
            if let Some(d) = discovery
                .as_ref()
                .filter(|_| startup.elapsed() < SCRIPT_APPEAR_GRACE)
            {
                let mut next = d.find(Source::Successor(&active));
                if steam && next.is_none() {
                    if let Some(search) =
                        created(&active.handle).and_then(|at| steam_successor(d, at))
                    {
                        if announced {
                            let _ = events.send(LaunchEvent::Handoff(info.played));
                        }
                        match wait_for_handoff(
                            || search.find(Source::Steam),
                            Instant::now() + STEAM_HANDOFF_GRACE,
                            announced,
                            commands,
                            events,
                        ) {
                            Handoff::Found(process) => next = Some(process),
                            Handoff::TimedOut => {}
                            Handoff::Cancelled => {
                                info.cancelled = !announced;
                                return Ok(info);
                            }
                        }
                    }
                }
                if let Some(next) = next {
                    active = next;
                    started = Instant::now();
                    if announced {
                        let _ = events.send(LaunchEvent::CanStop(false));
                        if steam {
                            let _ = events.send(LaunchEvent::Resumed(started - info.played));
                        }
                    }
                    info.via_image_watch = true;
                    continue;
                }
            }
            if !announced {
                return Err("The Steam game closed before startup completed.".into());
            }
            if !info.via_image_watch {
                info.code = active.code();
            }
            return Ok(info);
        }

        match commands.recv_timeout(POLL) {
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(info),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Ok(Stop::CancelWait) if !announced => {
                info.cancelled = true;
                return Ok(info);
            }
            Ok(Stop::CancelWait) => {
                let _ = events.send(LaunchEvent::StopFailed(
                    "The game has already started.".into(),
                ));
            }
            Ok(Stop::Terminate) if info.stopped => continue,
            Ok(Stop::Terminate) => match active.terminate() {
                Ok(()) => info.stopped = true,
                Err(e) => {
                    let _ = events.send(LaunchEvent::StopFailed(e));
                }
            },
        }
    }
}

pub fn is_elevated() -> bool {
    marquee_asio_admin::reg::is_elevated()
}

/// Keep a housekeeping console tool (reg, a `cmd /c start`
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
    #[cfg(windows)]
    use std::os::windows::io::AsHandle;

    #[test]
    fn watcher_wakes_only_for_delivered_events() {
        let (wake, wakes) = mpsc::channel();
        let (events, rx) = event_channel(move || wake.send(()).unwrap());
        assert!(wakes.try_recv().is_err());
        assert!(events.send(LaunchEvent::CanStop(true)).is_ok());
        wakes.try_recv().unwrap();
        assert!(matches!(rx.try_recv(), Ok(LaunchEvent::CanStop(true))));
        drop(rx);
        assert!(events.send(LaunchEvent::CanStop(false)).is_err());
        assert!(wakes.try_recv().is_err());
    }

    #[test]
    fn arcade_validation_precedes_disk_work_and_respects_the_ini_choice() {
        let id = uuid::Uuid::new_v4();
        let mut req = Request {
            game: GameEntry {
                folder: "Game".into(),
                ..Default::default()
            },
            server: ServerProfile {
                id,
                ..srv("http://server.local/", "ABC")
            },
            config_mode: false,
            libraries: Vec::new(),
        };
        assert!(req.validate().is_err());
        req.game.server_id = Some(id);
        assert!(req.validate().is_ok());
        req.server.pcbid.clear();
        assert!(req.validate().is_err());
        req.server.segatools = true;
        assert!(req.validate().is_err());
        req.game.segatools = true;
        assert!(req.validate().is_ok());
        req.server.url = "http:///missing".into();
        assert!(req.validate().is_err());
        req.server = ServerProfile::default();
        assert!(req.validate().is_err());
        req.game.server_id = None;
        assert!(req.validate().is_ok());
        req.game.track_image = "*.exe".into();
        assert!(req.validate().is_err());
    }

    #[test]
    fn edits_to_the_same_game_or_server_invalidate_the_pending_launch() {
        let req = Request {
            game: GameEntry::default(),
            server: srv("http://old/", "ABC"),
            config_mode: false,
            libraries: Vec::new(),
        };
        let mut game = req.game.clone();
        game.icon_path = "new.png".into();
        assert!(req.matches(&game, &req.server, &[]));
        game.args.push("-w".into());
        assert!(!req.matches(&game, &req.server, &[]));
        assert!(!req.matches(&req.game, &srv("http://new/", "ABC"), &[]));
        assert!(!req.matches(&req.game, &req.server, &["new".into()]));
    }

    #[test]
    fn stale_steam_preflight_is_rejected_before_submission() {
        let game = GameEntry {
            steam_appid: 42,
            ..Default::default()
        };
        let plan = Preflight {
            request: Request {
                game: GameEntry {
                    track_image: "previous.exe".into(),
                    ..game.clone()
                },
                server: ServerProfile::default(),
                config_mode: false,
                libraries: Vec::new(),
            },
            command: None,
            search: Search::Steam(SteamPlan {
                appid: 42,
                image: Some("previous.exe".into()),
                root: PathBuf::new(),
                paths: Vec::new(),
            }),
        };
        assert!(matches!(
            launch_prepared(&game, &ServerProfile::default(), false, &[], plan),
            Err(message) if message.contains("settings changed")
        ));
    }

    #[test]
    #[cfg(windows)]
    fn steam_handoff_retries_then_honours_timeout_and_pending_cancel() {
        let (stop, commands) = mpsc::channel();
        let (events, _rx) = event_channel(|| {});
        let mut polls = 0;
        let deadline = || Instant::now() + Duration::from_secs(3);
        let result = wait_for_handoff(
            || {
                polls += 1;
                (polls == 2).then_some(42)
            },
            deadline(),
            false,
            &commands,
            &events,
        );
        assert!(matches!(result, Handoff::Found(42)));
        assert!(matches!(
            wait_for_handoff(|| Some(42), Instant::now(), false, &commands, &events),
            Handoff::TimedOut
        ));
        stop.send(Stop::CancelWait).unwrap();
        assert!(matches!(
            wait_for_handoff(|| Some(42), deadline(), false, &commands, &events),
            Handoff::Cancelled
        ));
    }

    #[test]
    #[cfg(windows)]
    fn delayed_steam_handoff_retains_verified_allowlist_and_advances_cutoff() {
        let root = PathBuf::from(r"D:\Steam\common\Game");
        let target = root.join("Game.exe");
        let mut discovery = Discovery {
            root: root.clone(),
            image: Some("Game.exe".into()),
            steam_paths: Some(vec![target.clone()]),
            exact: false,
            since: 500,
        };
        let delayed = steam_successor(&discovery, 600).unwrap();
        assert!(!delayed.matches(&target, 600));
        assert!(delayed.matches(&target, 601));
        assert!(!delayed.matches(&root.join("other/Game.exe"), 601));
        discovery.steam_paths = None;
        assert!(steam_successor(&discovery, 600).is_none());
    }

    #[test]
    #[cfg(windows)]
    fn accepted_stop_waits_for_confirmed_exit_without_reporting_a_crash() {
        let mut child = idle_shell();
        let _keep_open = child.stdin.take().unwrap();
        let (stop, commands) = mpsc::channel();
        let (events, rx) = event_channel(|| {});
        stop.send(Stop::Terminate).unwrap();
        let info = watch(child, Search::Direct, &commands, &events).unwrap();
        assert!(info.stopped);
        assert!(info.code.is_none());
        assert!(!rx
            .try_iter()
            .any(|e| matches!(e, LaunchEvent::StopFailed(_))));
    }

    #[test]
    #[cfg(windows)]
    fn discovery_rejects_old_instances_wrong_paths_and_unlisted_binaries() {
        let root = PathBuf::from(r"D:\Steam\common\Game");
        let target = root.join("Binaries/Win64/Game.exe");
        let mut discovery = Discovery {
            root: root.clone(),
            image: Some("game.exe".into()),
            steam_paths: Some(vec![target.clone()]),
            exact: false,
            since: 500,
        };
        assert!(discovery.matches(&target, 501));
        assert!(!discovery.matches(&target, 499));
        assert!(!discovery.matches(&root.join("Other/Game.exe"), 501));
        assert!(!discovery.matches(&root.join("Helper.exe"), 501));
        assert!(!discovery.matches(Path::new(r"D:\Steam\common\Game2\Game.exe"), 501));
        discovery.steam_paths = None;
        assert!(discovery.matches(&target, 501));
        discovery.exact = true;
        assert!(!discovery.matches(&target, 501));
        assert!(discovery.matches(&root.join("Game.exe"), 501));
    }

    #[cfg(windows)]
    fn idle_shell() -> Child {
        use std::process::Stdio;
        let mut command = Command::new(system32_exe("cmd.exe"));
        no_console(&mut command);
        command
            .args(["/d", "/q", "/k"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[cfg(windows)]
    fn shell_discovery(parent: &Process) -> Discovery {
        let exe = image_path(&parent.handle).unwrap();
        Discovery {
            root: exe.parent().unwrap().to_owned(),
            image: Some("cmd.exe".into()),
            steam_paths: None,
            exact: true,
            since: created(&parent.handle).unwrap(),
        }
    }

    #[test]
    #[cfg(windows)]
    fn newer_same_image_is_read_only_and_cannot_replace_the_original() {
        let mut original = idle_shell();
        let parent = Process {
            handle: original.as_handle().try_clone_to_owned().unwrap(),
            can_stop: true,
        };
        let mut discovery = shell_discovery(&parent);
        std::thread::sleep(Duration::from_millis(32));
        let mut independent = idle_shell();
        original.kill().unwrap();
        original.wait().unwrap();

        // Simulate a stale snapshot that names our process as the parent
        // of a PID that now belongs to an independent instance.
        let entry = PROCESSENTRY32W {
            th32ProcessID: independent.id(),
            th32ParentProcessID: parent.pid(),
            ..Default::default()
        };
        let (_, observed) = discovery
            .candidate(&entry, Source::Script(&parent))
            .unwrap();
        assert!(!observed.can_stop);
        assert!(observed.terminate().is_err());
        assert!(discovery
            .candidate(&entry, Source::Successor(&parent))
            .is_none());
        assert!(discovery.find(Source::Successor(&parent)).is_none());

        discovery.steam_paths = Some(vec![image_path(&observed.handle).unwrap()]);
        let (_, steam) = discovery.candidate(&entry, Source::Steam).unwrap();
        assert!(!steam.can_stop);
        assert!(steam.terminate().is_err());
        assert!(independent.try_wait().unwrap().is_none());
        independent.kill().unwrap();
        independent.wait().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn queued_terminate_cannot_follow_a_verified_child_across_handoff() {
        use std::io::Write;
        let mut original = idle_shell();
        let parent = Process {
            handle: original.as_handle().try_clone_to_owned().unwrap(),
            can_stop: true,
        };
        let discovery = shell_discovery(&parent);
        let exe = image_path(&parent.handle).unwrap();
        let mut input = original.stdin.take().unwrap();
        std::thread::sleep(Duration::from_millis(32));
        writeln!(
            input,
            "\"{}\" /d /q /k\r",
            system32_exe("cmd.exe").display()
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let successor = loop {
            if let Some(p) = discovery.find(Source::Successor(&parent)) {
                break p;
            }
            assert!(Instant::now() < deadline, "nested shell did not start");
            std::thread::sleep(Duration::from_millis(25));
        };
        original.kill().unwrap();
        original.wait().unwrap();
        // The same verified child would be stoppable as the script's
        // initial target. A handoff after Started must not grant that right.
        let initial = discovery.find(Source::Script(&parent)).unwrap();
        assert_eq!(initial.pid(), successor.pid());
        assert!(initial.can_stop);
        assert!(!successor.can_stop);

        let (stop, commands) = mpsc::channel();
        let (events, rx) = event_channel(|| {});
        stop.send(Stop::Terminate).unwrap();
        drop(stop);
        let info = watch(original, Search::Spice(exe), &commands, &events).unwrap();
        assert!(info.via_image_watch && !info.stopped);
        assert!(matches!(rx.try_recv(), Ok(LaunchEvent::Started(_))));
        assert!(matches!(rx.try_recv(), Ok(LaunchEvent::CanStop(true))));
        assert!(matches!(rx.try_recv(), Ok(LaunchEvent::CanStop(false))));
        assert!(matches!(rx.try_recv(), Ok(LaunchEvent::StopFailed(_))));
        assert!(!successor.exited(0).unwrap());
        initial.terminate().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn failed_stop_preserves_tracking_and_stop_only_affects_owned_handle() {
        let mut unrelated = idle_shell();
        let mut owned = idle_shell();
        let _keep_open = owned.stdin.take().unwrap();
        let mut process = Process {
            handle: owned.into(),
            can_stop: false,
        };
        assert!(process.terminate().is_err());
        assert!(!process.exited(0).unwrap());
        process.can_stop = true;
        process.terminate().unwrap();
        assert!(process.exited(5_000).unwrap());
        assert!(unrelated.try_wait().unwrap().is_none());
        unrelated.kill().unwrap();
        unrelated.wait().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn queued_wait_cancellation_wins_even_when_the_image_is_already_available() {
        let mut child = idle_shell();
        let _keep_open = child.stdin.take().unwrap();
        let script = Process {
            handle: child.as_handle().try_clone_to_owned().unwrap(),
            can_stop: true,
        };
        let discovery = shell_discovery(&script);
        assert_eq!(
            discovery.find(Source::Script(&script)).unwrap().pid(),
            script.pid()
        );
        let (stop, commands) = mpsc::channel();
        let (events, rx) = event_channel(|| {});
        stop.send(Stop::CancelWait).unwrap();
        let search = Search::Script {
            dir: discovery.root,
            image: "cmd.exe".into(),
        };
        let info = watch(child, search, &commands, &events).unwrap();
        assert!(info.cancelled && !info.stopped);
        assert!(rx.try_recv().is_err());
        assert!(!script.exited(0).unwrap());
        script.terminate().unwrap();
    }

    #[test]
    #[cfg(windows)]
    fn cancelling_handoff_does_not_count_a_play_or_kill_the_script() {
        let mut child = idle_shell();
        let _keep_open = child.stdin.take().unwrap();
        let script = Process {
            handle: child.as_handle().try_clone_to_owned().unwrap(),
            can_stop: true,
        };
        let (stop, commands) = mpsc::channel();
        let (events, rx) = event_channel(|| {});
        stop.send(Stop::CancelWait).unwrap();
        let search = Search::Script {
            dir: std::env::temp_dir(),
            image: format!("{}.exe", uuid::Uuid::new_v4()),
        };
        let info = watch(child, search, &commands, &events).unwrap();
        assert!(info.cancelled && !info.stopped);
        assert_eq!(info.played, Duration::ZERO);
        assert!(rx.try_recv().is_err());
        assert!(!script.exited(0).unwrap());
        script.terminate().unwrap();
    }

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
    #[cfg(windows)]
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

        let launch = launch_game(&game, &ServerProfile::default(), false, &[]).unwrap();
        loop {
            let event = launch.events.recv_timeout(Duration::from_secs(10)).unwrap();
            if let LaunchEvent::Exited(result) = event {
                assert_eq!(result.unwrap().code, Some(0));
                break;
            }
        }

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
