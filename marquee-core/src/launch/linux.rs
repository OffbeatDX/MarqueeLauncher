//! Own the direct child. Processes discovered after a Steam/script handoff
//! are observed only; never signal a process found by name.
use super::*;
use std::collections::HashSet;
use std::fs;

pub(super) fn spice_program(exe: PathBuf) -> PathBuf {
    if matches!(
        exe.file_name().and_then(|n| n.to_str()),
        Some("spice64.exe" | "spice.exe")
    ) {
        let host = exe.with_extension("");
        if host.is_file() {
            return host;
        }
    }
    exe
}

// The native Spice host has to see the final geometry before it chooses the
// two window rectangles. It already restores the layout on game exit.
pub(super) fn host_rotates(exe: &Path, game: &GameEntry) -> bool {
    matches!(
        exe.file_name().and_then(|n| n.to_str()),
        Some("spice64" | "spice")
    ) && !tokenize_args(&game.args)
        .iter()
        .any(|a| a == "--no-profile")
}

pub(super) fn with_rotation(
    args: Vec<String>,
    degrees: Option<i32>,
) -> Result<Vec<String>, String> {
    let value = match degrees {
        None => return Ok(args),
        Some(90) => "0",
        Some(270) => "1",
        Some(0) => "2",
        Some(180) => "3",
        _ => return Err("Invalid screen rotation. Choose an angle in Edit Game.".into()),
    };
    // An explicit choice in Edit Game overrides an older hand-written flag
    // for this launch only. No change preserves the user's arguments exactly.
    let mut result = vec!["-autoorientation".into(), value.into()];
    let mut tokens = args.into_iter().peekable();
    while let Some(arg) = tokens.next() {
        let key = arg.trim_start_matches('-');
        if key.len() != arg.len() {
            if key.eq_ignore_ascii_case("autoorientation")
                || key.eq_ignore_ascii_case("sp2x-autoorientation")
            {
                tokens.next_if(|v| !v.starts_with('-'));
                continue;
            }
            if key.eq_ignore_ascii_case("adjustorientation") {
                continue;
            }
        }
        result.push(arg);
    }
    Ok(result)
}

pub(super) fn command_for(target: &Path) -> Command {
    // Resolve against the launcher's cwd before changing to the game's workdir.
    let target = std::path::absolute(target).unwrap_or_else(|_| target.to_owned());
    let extension = target
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("exe") => {
            let mut cmd = crate::platform::linux_command("wine");
            cmd.arg(target);
            cmd
        }
        Some("bat" | "cmd") => {
            let mut cmd = crate::platform::linux_command("wine");
            cmd.args(["start", "/wait", "/unix"]).arg(target);
            cmd
        }
        _ => crate::platform::linux_command(target),
    }
}

fn processes() -> impl Iterator<Item = PathBuf> {
    fs::read_dir("/proc")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| {
            e.file_name()
                .as_encoded_bytes()
                .iter()
                .all(u8::is_ascii_digit)
        })
        .map(|e| e.path())
}

pub(super) fn snapshot(search: &Search) -> HashSet<PathBuf> {
    match search {
        Search::Steam(_) | Search::Script { .. } => processes().collect(),
        _ => HashSet::new(),
    }
}

fn matches_game(search: &Search, exe: &Path) -> bool {
    match search {
        Search::Script { dir, image } => {
            exe.starts_with(dir) && exe.file_name() == Some(image.as_ref())
        }
        Search::Steam(plan) => exe.starts_with(&plan.root) && plan.paths.iter().any(|p| p == exe),
        _ => false,
    }
}

pub(super) fn watch(
    (mut child, previous): (Child, HashSet<PathBuf>),
    mut search: Search,
    commands: &mpsc::Receiver<Stop>,
    events: &EventSender,
) -> Result<ExitInfo, String> {
    let mut info = ExitInfo {
        code: None,
        via_image_watch: false,
        played: Duration::ZERO,
        stopped: false,
        cancelled: false,
    };
    let mut started = Instant::now();
    if let Search::Spice(exe) = &search {
        log::debug!("Watching Spice host {}", exe.display());
    }
    if matches!(search, Search::Steam(_) | Search::Script { .. }) {
        let timeout = match &mut search {
            Search::Steam(plan) => {
                log::debug!("Waiting for Steam game {:?}", plan.image);
                Duration::from_secs(180)
            }
            Search::Script { dir, .. } => {
                *dir = dir.canonicalize().map_err(|e| e.to_string())?;
                Duration::from_secs(20)
            }
            _ => unreachable!(),
        };
        // Reap the URL handler / script even when the user cancels observation.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        let (proc, path) = loop {
            let found = processes().filter(|p| !previous.contains(p)).find_map(|p| {
                let exe = fs::read_link(p.join("exe")).ok()?;
                matches_game(&search, &exe).then_some((p, exe))
            });
            let delay = if found.is_some() {
                Duration::ZERO
            } else {
                Duration::from_millis(250)
            };
            match commands.recv_timeout(delay) {
                Ok(Stop::CancelWait) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    info.cancelled = true;
                    return Ok(info);
                }
                Ok(Stop::Terminate) => {
                    let _ = events.send(LaunchEvent::StopFailed(
                        "Waiting for the game to start".into(),
                    ));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
            if let Some(pair) = found {
                break pair;
            }
            if started.elapsed() > timeout {
                return Err(
                    "Game process not detected. Check the game process and installation folder."
                        .into(),
                );
            }
        };
        info.via_image_watch = true;
        started = Instant::now();
        let _ = events.send(LaunchEvent::Started(started));
        let _ = events.send(LaunchEvent::CanStop(false));
        while fs::read_link(proc.join("exe")).as_ref().ok() == Some(&path) {
            std::thread::sleep(Duration::from_millis(250));
        }
    } else {
        let _ = events.send(LaunchEvent::Started(started));
        let _ = events.send(LaunchEvent::CanStop(true));
        let mut requested: Option<Instant> = None;
        loop {
            if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
                if !info.stopped {
                    info.code = Some(status.code().unwrap_or(-1));
                }
                break;
            }
            if requested.is_some_and(|at| at.elapsed() >= Duration::from_secs(8)) {
                requested = None;
                if let Err(e) = child.kill() {
                    info.stopped = false;
                    let _ = events.send(LaunchEvent::StopFailed(e.to_string()));
                }
            }
            match commands.recv_timeout(Duration::from_millis(80)) {
                Ok(Stop::Terminate) if !info.stopped => {
                    // Give the Spice host time to restore monitors and shut down Wine.
                    // SAFETY: this is our own unreaped child, so its PID cannot be reused.
                    if unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) } == 0 {
                        info.stopped = true;
                        requested = Some(Instant::now());
                    } else {
                        let _ = events.send(LaunchEvent::StopFailed(
                            std::io::Error::last_os_error().to_string(),
                        ));
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = child.wait();
                    break;
                }
                _ => (),
            }
        }
    }
    info.played = started.elapsed();
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn finished(launch: &Launch) -> ExitInfo {
        loop {
            let event = launch.events.recv_timeout(Duration::from_secs(5)).unwrap();
            if let LaunchEvent::Exited(result) = event {
                return result.unwrap();
            }
        }
    }

    #[test]
    fn rotation_matches_spice_and_preserves_service_arguments() {
        let args = tokenize_args(&[
            "-sp2x-autoorientation 0 -scard".into(),
            "-url http://example.test/ -p ID".into(),
        ]);
        assert_eq!(with_rotation(args.clone(), None).unwrap(), args);
        for (deg, value) in [(0, "2"), (90, "0"), (180, "3"), (270, "1")] {
            assert_eq!(
                with_rotation(args.clone(), Some(deg)).unwrap(),
                [
                    "-autoorientation",
                    value,
                    "-scard",
                    "-url",
                    "http://example.test/",
                    "-p",
                    "ID"
                ]
            );
        }
        assert!(with_rotation(args, Some(360)).is_err());
    }

    #[test]
    fn spice_host_runs_in_original_folder_with_literal_args_and_profile() {
        let dir = std::env::temp_dir().join(format!("marquee test {}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let host = dir.join("spice64");
        fs::write(dir.join("spice64.exe"), b"Windows payload").unwrap();
        fs::write(&host, "#!/bin/sh\nprintf '%s\\n' \"$@\" > arguments\n").unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o700)).unwrap();
        let mut game = GameEntry {
            folder: dir.to_string_lossy().into_owned(),
            screen_rotation: Some(270),
            args: vec![r#"-ea -scard --wine-prefix "A & B" -url stale -p old"#.into()],
            ..Default::default()
        };
        let local = launch_game(&game, &ServerProfile::default(), true, &[]).unwrap();
        assert_eq!(finished(&local).code, Some(0));
        let args = || fs::read_to_string(dir.join("arguments")).unwrap();
        assert_eq!(args(), "-scard\n--wine-prefix\nA & B\n-ea\n-cfg\n");

        let rotated = launch_game(&game, &ServerProfile::default(), false, &[]).unwrap();
        assert_eq!(finished(&rotated).code, Some(0));
        assert_eq!(
            args(),
            "-autoorientation\n1\n-scard\n--wine-prefix\nA & B\n-ea\n"
        );
        game.screen_rotation = None;
        let server = ServerProfile {
            id: uuid::Uuid::new_v4(),
            url: "https://example.test/".into(),
            pcbid: "TEST".into(),
            ..Default::default()
        };
        game.server_id = Some(server.id);
        assert!(launch_game(&game, &ServerProfile::default(), false, &[]).is_err());
        let remote = launch_game(&game, &server, false, &[]).unwrap();
        assert_eq!(finished(&remote).code, Some(0));
        assert_eq!(
            args(),
            "-scard\n--wine-prefix\nA & B\n-url\nhttps://example.test/\n-p\nTEST\n"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn windows_programs_use_wine_and_native_programs_run_directly() {
        assert_eq!(
            command_for(Path::new("/game/My game")).get_program(),
            "/game/My game"
        );
        let batch = command_for(Path::new("/game/Start game.bat"));
        assert_eq!(
            batch.get_args().collect::<Vec<_>>(),
            ["start", "/wait", "/unix", "/game/Start game.bat"]
        );
        let wine = command_for(Path::new("/game/My game.EXE"));
        assert_eq!(wine.get_program(), "wine");
        assert_eq!(wine.get_args().collect::<Vec<_>>(), ["/game/My game.EXE"]);
    }

    #[test]
    fn stop_reaps_the_native_child() {
        let game = GameEntry {
            generic: true,
            exe: "/bin/sleep".into(),
            args: vec!["20".into()],
            ..Default::default()
        };
        let launch = launch_game(&game, &ServerProfile::default(), false, &[]).unwrap();
        assert!(matches!(
            launch.events.recv_timeout(Duration::from_secs(2)),
            Ok(LaunchEvent::Started(_))
        ));
        launch.stop.send(Stop::Terminate).unwrap();
        let info = finished(&launch);
        assert!(info.stopped && !info.cancelled && info.code.is_none());
    }
}
