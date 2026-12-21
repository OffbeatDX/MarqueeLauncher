//! Own the direct child. Processes discovered after a Steam/script handoff
//! are observed only; never signal a process found by name.
use super::*;
use std::collections::HashSet;
use std::fs;

impl Search {
    pub(super) fn host_rotates(&self) -> bool {
        matches!(
            self,
            Self::Spice {
                host_rotates: true,
                ..
            }
        )
    }
}

pub(super) fn prepare_spice(
    request: &Request,
    find_binary: impl FnOnce() -> Option<PathBuf>,
) -> Result<(Option<Command>, Search), String> {
    let game = &request.game;
    let folder = Path::new(&game.folder);
    let rel = safe_relative_exe(&game.exe)?;
    // Both spellings occur in saved libraries. Prefer an existing per-game
    // host, but allow a legacy entry to outlive the host it was created for.
    let (exe, legacy) = match rel.to_str() {
        Some("spice64.exe" | "spice64" | "spice.exe" | "spice") => {
            let host = folder.join(rel).with_extension("");
            if host.is_file() {
                (host, true)
            } else {
                (host.with_extension("exe"), false)
            }
        }
        _ => (folder.join(rel), false),
    };
    if !exe.is_file() {
        return Err(format!("{} not found in {}", game.exe, game.folder));
    }

    let spice2tux = if legacy { None } else { find_binary() };
    // Both hosts choose their window geometry after rotating the display and
    // restore it on exit. Without profiles, Marquee must handle rotation.
    let host_rotates = (legacy || spice2tux.is_some())
        && !tokenize_args(&game.args)
            .iter()
            .any(|a| a == "--no-profile");
    let mut cmd = if let Some(bin) = spice2tux {
        let mut cmd = crate::platform::linux_command(bin);
        let game_dir = std::path::absolute(folder).map_err(|e| e.to_string())?;
        cmd.arg("--game")
            .arg(game_dir)
            .arg("--exe")
            .arg(exe.file_name().expect("validated executable name"));
        cmd
    } else {
        command_for(&exe)
    };
    let search = Search::Spice { exe, host_rotates };
    let mut args = compose_args(&game.args, &request.server, request.config_mode);
    if !request.config_mode && search.host_rotates() {
        args = with_rotation(args, game.screen_rotation)?;
    }
    cmd.current_dir(folder).args(args);
    Ok((Some(cmd), search))
}

fn with_rotation(args: Vec<String>, degrees: Option<i32>) -> Result<Vec<String>, String> {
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
    if let Search::Spice { exe, .. } = &search {
        log::debug!("Watching Spice launch for {}", exe.display());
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

    fn spice_request() -> (PathBuf, Request) {
        let dir = std::env::temp_dir().join(format!("marquee test {}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let game = GameEntry {
            folder: dir.to_string_lossy().into_owned(),
            screen_rotation: Some(270),
            ..Default::default()
        };
        let request = Request {
            game,
            server: ServerProfile::default(),
            config_mode: false,
            libraries: Vec::new(),
        };
        (dir, request)
    }

    fn plan_with(request: &Request, spice2tux: Option<&Path>) -> Preflight {
        let (command, search) = prepare_spice(request, || spice2tux.map(Path::to_owned)).unwrap();
        Preflight {
            request: request.clone(),
            command,
            search,
        }
    }

    #[test]
    fn spice2tux_runs_in_game_folder_with_literal_args_and_delegated_rotation() {
        let (dir, mut request) = spice_request();
        let bin = dir.join("bin/spice2tux");
        fs::create_dir(dir.join("bin")).unwrap();
        fs::write(&bin, "#!/bin/sh\nprintf '%s\\n' \"$@\" > arguments\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join("spice64.exe"), []).unwrap();
        request.game.args = vec![
            "-autoorientation 2 -adjustorientation -sp2x-autoorientation 3".into(),
            r#"--gpu-profile peak --wine-prefix "A & B" -iidxtdj -scard -url old -p old"#.into(),
        ];
        let plan = plan_with(&request, Some(&bin));
        assert!(plan.search.host_rotates());
        assert!(plan.rotate_for_launch().unwrap().is_none());
        let launch = launch_prepared(&request.game, &request.server, false, &[], plan).unwrap();
        assert!(!launch.waiting);
        assert_eq!(finished(&launch).code, Some(0));
        let args = fs::read_to_string(dir.join("arguments")).unwrap();
        assert_eq!(
            args.lines().collect::<Vec<_>>(),
            [
                "--game",
                &request.game.folder,
                "--exe",
                "spice64.exe",
                "-autoorientation",
                "1",
                "--gpu-profile",
                "peak",
                "--wine-prefix",
                "A & B",
                "-iidxtdj",
                "-scard",
                "-ea"
            ]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn both_library_spellings_resolve_to_payload_then_prefer_legacy_host() {
        let (dir, mut request) = spice_request();
        let bin = dir.join("spice2tux");
        for stem in ["spice", "spice64"] {
            let payload = format!("{stem}.exe");
            let host = dir.join(stem);
            fs::write(dir.join(&payload), []).unwrap();
            for name in [stem, &payload] {
                request.game.exe = name.into();
                let plan = plan_with(&request, Some(&bin));
                let cmd = plan.command.unwrap();
                assert_eq!(cmd.get_program(), bin);
                assert_eq!(cmd.get_args().nth(3).unwrap(), payload.as_str());
                assert!(plan.search.host_rotates());

                let plan = plan_with(&request, None);
                let cmd = plan.command.unwrap();
                assert_eq!(cmd.get_program(), "wine");
                assert_eq!(cmd.get_current_dir(), Some(dir.as_path()));
                assert_eq!(
                    cmd.get_args().collect::<Vec<_>>(),
                    [dir.join(&payload), "-ea".into()]
                );
                assert!(!plan.search.host_rotates());
            }
            fs::write(&host, []).unwrap();
            for name in [stem, &payload] {
                request.game.exe = name.into();
                let plan = plan_with(&request, Some(&bin));
                let cmd = plan.command.unwrap();
                assert_eq!(cmd.get_program(), host);
                assert_eq!(
                    cmd.get_args().collect::<Vec<_>>(),
                    ["-autoorientation", "1", "-ea"]
                );
                assert!(plan.search.host_rotates());
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn missing_or_invalid_targets_fail_before_runner_lookup() {
        let (dir, mut request) = spice_request();
        fs::create_dir(dir.join("spice64.exe")).unwrap();
        for name in ["spice64.exe", "spice64", "custom.exe"] {
            request.game.exe = name.into();
            let err = prepare_spice(&request, || unreachable!()).err().unwrap();
            assert_eq!(err, format!("{name} not found in {}", dir.display()));
        }
        request.game.exe = "../spice64.exe".into();
        assert!(prepare_spice(&request, || unreachable!()).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn no_profile_and_config_mode_bypass_host_orientation_override() {
        let (dir, mut request) = spice_request();
        let bin = dir.join("spice2tux");
        fs::write(dir.join("spice64.exe"), []).unwrap();
        request.game.args = vec!["-scard --no-profile -autoorientation 3".into()];
        for legacy in [false, true] {
            if legacy {
                fs::write(dir.join("spice64"), []).unwrap();
            }
            let plan = plan_with(&request, Some(&bin));
            assert!(!plan.search.host_rotates());
            let skip = if legacy { 0 } else { 4 };
            assert_eq!(
                plan.command
                    .unwrap()
                    .get_args()
                    .skip(skip)
                    .collect::<Vec<_>>(),
                ["-scard", "--no-profile", "-autoorientation", "3", "-ea"]
            );
        }
        fs::remove_file(dir.join("spice64")).unwrap();
        request.game.args.clear();
        request.config_mode = true;
        let plan = plan_with(&request, Some(&bin));
        assert!(plan.rotate_for_launch().unwrap().is_none());
        assert_eq!(
            plan.command.unwrap().get_args().skip(4).collect::<Vec<_>>(),
            ["-ea", "-cfg"]
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn compose_preserves_host_options_while_replacing_service_arguments() {
        let flags = [
            "--software-recorder --gpu-profile peak --keep-refresh --audio-preset low",
            "--pw-quantum 64 --asio-buffer 128 --audio pipewire --fps --wine-effects",
            "--wine-keysounds --no-profile --refresh-120 --panel HDMI-1 --wine-prefix /prefix",
            "-autoorientation 0 -iidxtdj -scard",
        ];
        let args = vec![format!("-url stale {} -p old -ea", flags.join(" "))];
        let server = ServerProfile {
            url: "https://example.test/".into(),
            pcbid: "TEST".into(),
            ..Default::default()
        };
        assert_eq!(
            compose_args(&args, &server, true).join(" "),
            format!(
                "{} -url https://example.test/ -p TEST -cfg",
                flags.join(" ")
            )
        );
        assert_eq!(
            compose_args(&args, &ServerProfile::default(), false).join(" "),
            format!("{} -ea", flags.join(" "))
        );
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
