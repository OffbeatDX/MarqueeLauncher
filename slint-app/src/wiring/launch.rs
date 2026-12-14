use crate::config::{self, GameEntry, GameStats};
use crate::state::{LaunchPhase, Running, State};
use crate::ui_model::*;
use crate::{launch, AppWindow, Prefs, Recap, ToastKind};
use slint::{ComponentHandle, Model};
use std::cell::{Cell, RefCell};
use std::sync::atomic::Ordering;
use std::time::Duration;
use uuid::Uuid;

mod preparation;
pub(super) use preparation::preparing;

type EventDrain = std::rc::Rc<dyn Fn()>;
thread_local! {
    static EVENTS: RefCell<Option<(Uuid, EventDrain)>> = const { RefCell::new(None) };
    // A completed or skipped update can only hand off its original inputs.
    static PENDING_LAUNCH: RefCell<Option<launch::Request>> = const { RefCell::new(None) };
    /// Coordinated between `on_relaunch_crashed` and `on_record_playtime` on exit.
    static RELAUNCH_SCHEDULED: Cell<bool> = const { Cell::new(false) };
    static PENDING_EXIT_NOTE: RefCell<String> = const { RefCell::new(String::new()) };
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State {
        cfg,
        pid_state,
        view,
        relaunch,
        ..
    } = st;

    {
        let app_weak = app.as_weak();
        let st = st.clone();
        app.on_launch(move || {
            if let Some(app) = app_weak.upgrade() {
                start_game(&app, &app_weak, &st, false);
            }
        });
    }
    {
        let app_weak = app.as_weak();
        let st = st.clone();
        app.global::<Recap>().on_play_again(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            app.global::<Recap>().set_shown(false);
            let Some(pos) = recap_position(&app, &st) else {
                toast(
                    &app,
                    ToastKind::Info,
                    "This game is no longer in the library.",
                );
                return;
            };
            app.invoke_unfocus_search();
            app.set_focused_index(pos);
            app.invoke_launch();
        });
    }
    {
        let app_weak = app.as_weak();
        let st = st.clone();
        app.on_game_config(move || {
            if let Some(app) = app_weak.upgrade() {
                start_game(&app, &app_weak, &st, true);
            }
        });
    }
    {
        let app_weak = app.as_weak();
        let st = st.clone();
        app.on_launch_now(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if app.global::<Prefs>().get_spice_updating() {
                return;
            }
            if let Some(request) = PENDING_LAUNCH.with(RefCell::take) {
                preparation::begin(&app, &app_weak, &st, request);
            }
        });
    }
    {
        let app_weak = app.as_weak();
        app.global::<Prefs>()
            .on_cancel_spice(move |launch_installed| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                if !cancel_spice_update(&app) {
                    return;
                }
                if launch_installed && app.global::<Prefs>().get_spice_prelaunch() {
                    app.invoke_launch_now();
                } else {
                    PENDING_LAUNCH.with(RefCell::take);
                    toast(&app, ToastKind::Info, "spice2x update cancelled");
                }
            });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_record_playtime(move |game_id, secs| {
            // By id: the game may have been removed or the library reordered
            // while it ran, so the index it launched from can name another game.
            let Some(id) = parse_id(&game_id) else { return };
            let Some(i) = index_of(&cfg.borrow().library.games, id) else {
                return;
            };
            let before = cfg.borrow().stats_of(id);
            if secs > 0 {
                let r = cfg.borrow_mut().record_playtime(id, secs as u64);
                if let Some(app) = app_weak.upgrade() {
                    finish_save(Some(&app), "stats", r);
                } else {
                    config::report_save("stats", r);
                }
            }
            let s = cfg.borrow().stats_of(id);
            if let Some(mut row) = view.games.row_data(i) {
                row.play_count = s.launch_count.min(i32::MAX as u32) as i32;
                row.last_played = s.last_played.min(i32::MAX as u64) as i32;
                row.play_seconds = s.play_seconds.min(i32::MAX as u64) as i32;
                row.last_session = s.last_session.min(i32::MAX as u64) as i32;
                row.longest_session = s.longest_session.min(i32::MAX as u64) as i32;
                row.last_played_date = crate::clock::format_date(s.last_played).into();
                let name = row.name.clone();
                // In place when the sort leaves the row where it is, so the
                // carousel isn't rebuilt behind the recap.
                view.update_row(i, row);
                if let Some(app) = app_weak.upgrade() {
                    if let Some(pos) = view.display_of(i) {
                        app.set_focused_index(pos);
                    }
                    let skip_recap = RELAUNCH_SCHEDULED.with(Cell::take);
                    let exit_note = PENDING_EXIT_NOTE.with(|n| n.take());
                    if !skip_recap && secs >= RECAP_MIN_SECS as i32 {
                        let heat = cfg.borrow().heat(Some(id), super::stats::HEAT_WEEKS);
                        show_recap(&app, game_id, &name, &before, &s, heat, &exit_note);
                    }
                } else {
                    RELAUNCH_SCHEDULED.with(|f| f.set(false));
                    PENDING_EXIT_NOTE.with(|n| n.borrow_mut().clear());
                }
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let pid_state = pid_state.clone();
        let relaunch = relaunch.clone();
        let st = st.clone();
        app.on_stop(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let mut session = pid_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(running) = session.as_mut() else {
                drop(session);
                let pending = PENDING_LAUNCH.with(RefCell::take).is_some();
                if pending && !cancel_spice_update(&app) {
                    toast(
                        &app,
                        ToastKind::Info,
                        "Game launch cancelled. Installation will finish.",
                    );
                    return;
                }
                if pending || preparation::cancel() {
                    toast(&app, ToastKind::Info, "Launch cancelled");
                    return;
                }
                let mut retries = relaunch
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if retries.pending.is_some() {
                    *retries = Default::default();
                    drop(retries);
                    toast(&app, ToastKind::Info, "Relaunch cancelled");
                }
                return;
            };
            let requested = request_stop(running);
            drop(session);
            if requested {
                set_can_stop(&app, &st, false);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let relaunch = relaunch.clone();
        let st = st.clone();
        app.on_relaunch_crashed(move |id, code, has_code, secs, via_image| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let enabled = cfg.borrow().settings.relaunch_on_crash;
            // Gone if it was removed while it ran: nothing to relaunch.
            let Some(game_id) =
                parse_id(&id).filter(|&id| index_of(&cfg.borrow().library.games, id).is_some())
            else {
                return;
            };
            let code = if has_code { Some(code) } else { None };
            let secs = secs.max(0) as u64;

            let mut r = relaunch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            r.pending = None;
            let same = r.game_id == Some(game_id);
            let attempts = if !same || secs > 300 { 0 } else { r.attempts };
            let crash = enabled && !via_image && code.is_some_and(|c| c != 0);

            match should_relaunch(enabled, code, secs, via_image, attempts) {
                Some(delay) => {
                    // It's going straight back in: no recap for the crashed run.
                    RELAUNCH_SCHEDULED.with(|f| f.set(true));
                    PENDING_EXIT_NOTE.with(|n| n.borrow_mut().clear());
                    app.global::<Recap>().set_shown(false);
                    r.game_id = Some(game_id);
                    r.attempts = attempts + 1;
                    let ticket = Uuid::new_v4();
                    r.pending = Some(ticket);
                    let attempt_no = attempts + 1;
                    drop(r);
                    let aw = app.as_weak();
                    let st = st.clone();
                    slint::Timer::single_shot(delay, move || {
                        let Some(app) = aw.upgrade() else { return };
                        // A retry skips updating and still needs the original
                        // game to be selected after the backoff.
                        let mut retry = st
                            .relaunch
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if !take_retry(&mut retry, ticket) {
                            return;
                        }
                        drop(retry);
                        if !st.cfg.borrow().settings.relaunch_on_crash
                            || st
                                .pid_state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .is_some()
                            || app.global::<Prefs>().get_spice_updating()
                        {
                            return;
                        }
                        let Some(src) = index_of(&st.cfg.borrow().library.games, game_id) else {
                            return;
                        };
                        if let Some(request) = preparation::retry_request(&app, &st, src) {
                            preparation::begin(&app, &aw, &st, request);
                        }
                    });
                    toast(
                        &app,
                        ToastKind::Info,
                        format!(
                            "Game exited with code {}. Relaunching ({attempt_no}/3).",
                            code.unwrap_or_default()
                        ),
                    );
                }
                None => {
                    RELAUNCH_SCHEDULED.with(|f| f.set(false));
                    let note = code
                        .filter(|&c| c != 0 && !via_image)
                        .map(|c| format!("Exited with code {c}"))
                        .unwrap_or_default();
                    let gave_up = crash && attempts >= 3;
                    r.game_id = None;
                    r.attempts = 0;
                    drop(r);
                    if let Some(message) = quick_failure(code, secs, via_image, gave_up) {
                        toast(&app, ToastKind::Error, message);
                    } else if gave_up {
                        toast(
                            &app,
                            ToastKind::Error,
                            "Game crashed 3 times - auto-relaunch stopped",
                        );
                    }
                    PENDING_EXIT_NOTE.with(|n| *n.borrow_mut() = note);
                }
            }
        });
    }
}

/// Sessions shorter than this get no recap: they're usually a launch that
/// failed or was backed out of, and a card about them is noise.
const RECAP_MIN_SECS: u64 = 15;

/// Only called for natural exits when no automatic retry is scheduled.
fn quick_failure(code: Option<i32>, secs: u64, via_image: bool, gave_up: bool) -> Option<String> {
    let code = code.filter(|&c| c != 0 && !via_image && secs < RECAP_MIN_SECS)?;
    let retry = if gave_up {
        " Auto-relaunch stopped."
    } else {
        ""
    };
    Some(format!("Game exited with code {code}.{retry} Check the game folder, arguments and server settings."))
}

/// Playtime milestones, in hours, and play-count milestones.
const HOUR_MARKS: [u64; 9] = [1, 5, 10, 25, 50, 100, 250, 500, 1000];
const PLAY_MARKS: [u32; 7] = [10, 25, 50, 100, 250, 500, 1000];

/// What a finished session earned, for the recap card.
#[derive(Debug, PartialEq)]
struct RecapNotes {
    new_record: bool,
    milestone: String,
    next_milestone: String,
}

/// Pure so it can be unit-tested. `before` is the game's stats as the session
/// ended but before its playtime was added; the launch itself was counted at
/// launch, so `before` and `after` share a launch count.
fn recap_notes(before: &GameStats, after: &GameStats, secs: u64) -> RecapNotes {
    // A first session is trivially the longest; that's not a record.
    let new_record = before.longest_session > 0 && secs > before.longest_session;
    let crossed = HOUR_MARKS
        .iter()
        .rev()
        .find(|&&h| before.play_seconds < h * 3600 && after.play_seconds >= h * 3600);
    let milestone = match crossed {
        Some(&h) => format!("{} played", hours_label(h)),
        None if PLAY_MARKS.contains(&after.launch_count) => {
            format!("{} plays", after.launch_count)
        }
        None => String::new(),
    };
    let next_milestone = HOUR_MARKS
        .iter()
        .find(|&&h| h * 3600 > after.play_seconds)
        .map(|&h| {
            format!(
                "{} to {}",
                short_duration(h * 3600 - after.play_seconds),
                hours_label(h)
            )
        })
        .unwrap_or_else(|| "—".to_string());
    RecapNotes {
        new_record,
        milestone,
        next_milestone,
    }
}

fn hours_label(h: u64) -> String {
    if h == 1 {
        "1 hour".to_string()
    } else {
        format!("{h} hours")
    }
}

/// Matches `Format.playtime` in format.slint.
fn short_duration(secs: u64) -> String {
    match secs {
        0..=59 => "<1m".to_string(),
        60..=3599 => format!("{}m", secs / 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

fn show_recap(
    app: &AppWindow,
    game_id: slint::SharedString,
    name: &str,
    before: &GameStats,
    after: &GameStats,
    heat: Vec<i32>,
    exit_note: &str,
) {
    let clamp = |v: u64| v.min(i32::MAX as u64) as i32;
    let notes = recap_notes(before, after, after.last_session);
    let r = app.global::<Recap>();
    r.set_game_id(game_id);
    r.set_game(name.into());
    r.set_session_secs(clamp(after.last_session));
    r.set_total_secs(clamp(after.play_seconds));
    r.set_plays(after.launch_count.min(i32::MAX as u32) as i32);
    r.set_longest_secs(clamp(after.longest_session));
    if notes.new_record || !notes.milestone.is_empty() {
        crate::sound::play(crate::sound::Cue::Chime);
    }
    r.set_new_record(notes.new_record);
    r.set_milestone(notes.milestone.into());
    r.set_next_milestone(notes.next_milestone.into());
    r.set_exit_note(exit_note.into());
    r.set_heat(slint::ModelRc::from(std::rc::Rc::new(
        slint::VecModel::from(heat),
    )));
    r.invoke_open();
}

/// Normal launch validation needs the completed game in focus throughout preparation.
fn recap_position(app: &AppWindow, st: &State) -> Option<i32> {
    let id = parse_id(&app.global::<Recap>().get_game_id())?;
    let source = index_of(&st.cfg.borrow().library.games, id)?;
    // The marquee can change the query before Slint delivers search-changed.
    if st.view.search.borrow().as_str() != app.get_search_text().to_lowercase() {
        app.invoke_search_changed();
    }
    if st.view.display_of(source).is_none() {
        app.invoke_filter_chip("clear".into());
    }
    st.view.display_of(source)
}

/// The game's source index, if it is still in the library. Callbacks that
/// outlive a launch carry the game's id rather than its index: the library can
/// be reordered, or a game removed, while it runs.
fn index_of(games: &[GameEntry], id: Uuid) -> Option<usize> {
    games.iter().position(|g| g.id == id)
}

/// A game id as the exit callbacks carry it across the Slint boundary.
fn parse_id(s: &str) -> Option<Uuid> {
    Uuid::parse_str(s).ok()
}

fn take_retry(retry: &mut crate::state::Relaunch, ticket: Uuid) -> bool {
    if retry.pending != Some(ticket) {
        return false;
    }
    retry.pending = None;
    true
}

/// Decide whether a just-exited game should be relaunched, and after how long.
/// Pure so the crash heuristic can be unit-tested. `attempts` is the count of
/// consecutive auto-relaunches already made for this game (0 for the first).
fn should_relaunch(
    enabled: bool,
    code: Option<i32>,
    secs: u64,
    via_image: bool,
    attempts: u32,
) -> Option<Duration> {
    if !enabled || via_image {
        return None;
    }
    // A codeless exit (image-watch / unknown) is never treated as a crash.
    if !code.is_some_and(|c| c != 0) {
        return None;
    }
    // A long session resets the streak — this looks like a fresh crash.
    let effective = if secs > 300 { 0 } else { attempts };
    if effective >= 3 {
        return None;
    }
    Some(Duration::from_secs(2 * (effective as u64 + 1)))
}

pub(crate) fn start_game(
    app: &AppWindow,
    app_weak: &slint::Weak<AppWindow>,
    st: &State,
    config_mode: bool,
) {
    if preparing() {
        toast(
            app,
            ToastKind::Info,
            "Finishing launch preparation. Please wait.",
        );
        return;
    }
    let State {
        cfg,
        pid_state,
        view,
        ..
    } = st;
    let phase = pid_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|r| r.phase);
    if phase.is_some() || app.global::<Prefs>().get_spice_updating() {
        if phase == Some(LaunchPhase::Config) {
            toast(
                app,
                ToastKind::Info,
                "Close the spice2x config window first",
            );
        }
        return;
    }
    let Some(idx) = focused_game_index(app, view) else {
        return;
    };
    // A manual launch (including config or an update handoff) supersedes
    // any delayed crash retry, even when the new game exits before it fires.
    *st.relaunch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
    let Some(request) = preparation::request(app, st, idx, config_mode) else {
        return;
    };
    let (do_update, include_pre) = {
        let c = cfg.borrow();
        (
            c.settings.update_before_launch && request.game.is_spice() && request.game.auto_update,
            c.settings.include_pre_releases,
        )
    };
    if !do_update {
        preparation::begin(app, app_weak, st, request);
        return;
    }

    let folder = request.game.folder.clone();
    PENDING_LAUNCH.with(|c| c.replace(Some(request)));
    let job = start_spice_update(app, true);
    let worker = job.clone();
    let progress = progress_reporter(app_weak.clone(), job.clone());
    let aw = app_weak.clone();
    super::spice_worker::spawn(
        move || {
            let update = worker.before_launch(include_pre, std::path::Path::new(&folder), progress);
            Ok((update, config::cache_version().unwrap_or_default()))
        },
        move |result| {
            let Some(app) = aw.upgrade() else { return };
            if !finish_spice_update(&app, &job) {
                return;
            }
            match result {
                Ok((update, version)) => {
                    app.global::<Prefs>().set_spice_version(version.into());
                    if let Err(e) = update {
                        toast(&app, ToastKind::Error, format!("Update skipped: {e}"));
                    }
                    app.invoke_launch_now();
                }
                Err(e) => {
                    PENDING_LAUNCH.with(RefCell::take);
                    toast(&app, ToastKind::Error, e);
                }
            }
        },
    );
}

fn launch_prepared(
    app: &AppWindow,
    app_weak: &slint::Weak<AppWindow>,
    st: &State,
    request: &launch::Request,
    prepared: launch::Preflight,
) {
    let pid_state = &st.pid_state;
    let game = &request.game;
    let id = game.id;
    let config_mode = request.config_mode;
    let restore_rotation = if config_mode {
        None
    } else {
        game.screen_rotation.and_then(|deg| {
            let prev = crate::display::current_rotation()?;
            crate::display::set_rotation(deg);
            Some(prev)
        })
    };

    // Touch goes to the main screen before the game process exists.
    if !config_mode {
        crate::touchroute::game_starting(game.touch_main);
    }
    let ticket = Uuid::new_v4();
    let result = launch::launch_notifying(
        game,
        &request.server,
        config_mode,
        &request.libraries,
        prepared,
        move || {
            let _ = slint::invoke_from_event_loop(move || drain_session(ticket));
        },
    );
    let launch = match result {
        Ok(launch) => launch,
        Err(e) => {
            if let Some(prev) = restore_rotation {
                crate::display::set_rotation(prev);
            }
            if !config_mode {
                crate::touchroute::game_ended();
            }
            toast(app, ToastKind::Error, e);
            return;
        }
    };
    let phase = if config_mode {
        LaunchPhase::Config
    } else if launch.waiting {
        LaunchPhase::Waiting
    } else {
        LaunchPhase::Playing
    };
    *pid_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Running {
        game_id: id,
        ticket,
        phase,
        stop: launch.stop,
        can_stop: true,
        restore_rotation,
    });
    crate::sound::game_started(!config_mode);
    if config_mode {
        toast(app, ToastKind::Success, "Opened spice2x config");
    } else {
        set_can_stop(app, st, true);
        super::session::begin(app);
        if launch.waiting {
            app.set_waiting_label(
                if game.steam_appid > 0 {
                    "WAITING FOR STEAM"
                } else {
                    "WAITING FOR GAME"
                }
                .into(),
            );
        }
        app.global::<Recap>().set_shown(false);
        app.set_running(true);
    }

    // One receiver per launch. Draining in order on the UI thread guarantees
    // even an immediate exit sees its own installed session and recorded start.
    let app_weak = app_weak.clone();
    let st = st.clone();
    let drain: EventDrain = std::rc::Rc::new(move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        loop {
            let event = match launch.events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    launch::LaunchEvent::Exited(Err("Game watcher stopped unexpectedly".into()))
                }
            };
            match event {
                launch::LaunchEvent::Started(started) if !config_mode => {
                    if let Some(r) = st
                        .pid_state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .as_mut()
                    {
                        if r.phase == LaunchPhase::Waiting {
                            r.phase = LaunchPhase::Playing;
                        }
                    }
                    // A pending confirmation to cancel discovery must never
                    // carry over to Stop once the actual game has started.
                    app.set_waiting_label(Default::default());
                    let mut cfg = st.cfg.borrow_mut();
                    super::session::playing(started);
                    if index_of(&cfg.library.games, id).is_some() {
                        let result = cfg.record_launch(id);
                        drop(cfg);
                        finish_save(Some(&app), "stats", result);
                    }
                }
                launch::LaunchEvent::Started(_) => {}
                launch::LaunchEvent::Handoff(played) => super::session::pause(played),
                launch::LaunchEvent::Resumed(started) => super::session::playing(started),
                launch::LaunchEvent::CanStop(allowed) => {
                    let enabled = {
                        let mut current = st
                            .pid_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(r) = current.as_mut() else { return };
                        r.can_stop = allowed;
                        allowed && r.phase != LaunchPhase::Stopping
                    };
                    set_can_stop(&app, &st, enabled);
                }
                launch::LaunchEvent::StopFailed(e) => {
                    let enabled = {
                        let mut current = st
                            .pid_state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        let Some(r) = current.as_mut() else { return };
                        r.phase = LaunchPhase::Playing;
                        r.can_stop
                    };
                    set_can_stop(&app, &st, enabled);
                    toast(&app, ToastKind::Error, format!("Couldn't stop game: {e}"));
                }
                launch::LaunchEvent::Exited(result) => {
                    finish_session(&app, &st, id, config_mode, result);
                    return;
                }
            }
        }
    });
    EVENTS.with(|slot| slot.replace(Some((ticket, drain))));
    // Cover notifications delivered during native window setup.
    drain_session(ticket);
}

fn drain_session(ticket: Uuid) {
    let drain = EVENTS.with(|slot| {
        slot.borrow()
            .as_ref()
            .filter(|(id, _)| *id == ticket)
            .map(|(_, f)| f.clone())
    });
    if let Some(drain) = drain {
        drain();
    }
}

fn set_can_stop(app: &AppWindow, st: &State, allowed: bool) {
    st.can_stop.store(allowed, Ordering::Relaxed);
    app.set_can_stop(allowed);
}

fn request_stop(running: &mut Running) -> bool {
    if !running.can_stop {
        return false;
    }
    let command = match running.phase {
        LaunchPhase::Config | LaunchPhase::Stopping => return false,
        LaunchPhase::Waiting => launch::Stop::CancelWait,
        LaunchPhase::Playing => launch::Stop::Terminate,
    };
    if running.stop.send(command).is_err() {
        return false;
    }
    running.phase = LaunchPhase::Stopping;
    true
}

fn clear_session(st: &State) -> bool {
    EVENTS.with(|slot| slot.take());
    let current = st
        .pid_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    // Stop can be in the command queue when the handle signals exit.
    let stopping = current
        .as_ref()
        .is_some_and(|r| r.phase == LaunchPhase::Stopping);
    if let Some(prev) = current.and_then(|r| r.restore_rotation) {
        crate::display::set_rotation(prev);
    }
    stopping
}

pub(crate) fn shutdown(st: &State) {
    super::session::shutdown();
    preparation::cancel();
    PENDING_LAUNCH.with(RefCell::take);
    abandon_spice_update();
    // Drop the command channel to detach the watcher without killing the
    // game. Restore the original display even if the game outlives the UI.
    clear_session(st);
    *st.relaunch
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
}

fn finish_session(
    app: &AppWindow,
    st: &State,
    id: Uuid,
    config_mode: bool,
    result: Result<launch::ExitInfo, String>,
) {
    let stopping = clear_session(st);
    crate::sound::game_ended();
    if !config_mode {
        super::session::end(app);
        app.set_waiting_label(Default::default());
        set_can_stop(app, st, true);
        app.set_running(false);
    }
    match result {
        Err(e) => {
            toast(app, ToastKind::Error, e);
        }
        Ok(info) if info.cancelled => toast(
            app,
            ToastKind::Info,
            "Tracking cancelled. The game may still start.",
        ),
        Ok(info) if !config_mode => {
            let secs = info.played.as_secs().min(i32::MAX as u64) as i32;
            let id = id.to_string();
            if info.stopped || stopping {
                *st.relaunch
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Default::default();
                RELAUNCH_SCHEDULED.with(|f| f.set(false));
                PENDING_EXIT_NOTE.with(|n| n.borrow_mut().clear());
            } else {
                app.invoke_relaunch_crashed(
                    id.as_str().into(),
                    info.code.unwrap_or_default(),
                    info.code.is_some(),
                    secs,
                    info.via_image_watch,
                );
            }
            app.invoke_record_playtime(id.as_str().into(), secs);
        }
        Ok(_) => {}
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn late_wake_never_drains_a_new_session() {
        let ticket = uuid::Uuid::new_v4();
        let calls = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = calls.clone();
        super::EVENTS.with(|slot| {
            slot.replace(Some((
                ticket,
                std::rc::Rc::new(move || {
                    seen.set(seen.get() + 1);
                    super::EVENTS.with(|slot| slot.take());
                }),
            )));
        });
        super::drain_session(uuid::Uuid::new_v4());
        assert_eq!(calls.get(), 0);
        super::drain_session(ticket);
        super::drain_session(ticket);
        assert_eq!(calls.get(), 1);
    }
    use super::{
        index_of, parse_id, quick_failure, recap_notes, request_stop, short_duration,
        should_relaunch, take_retry, RecapNotes,
    };
    use crate::config::{Config, GameEntry, GameStats};
    use crate::gamepad::{Action, Origin};
    use crate::launch::Stop;
    use crate::state::{LaunchPhase, Relaunch, Running, SortMode, State};
    use crate::ui_model::{apply_action, focused_game_index, to_ui_game_no_art};
    use crate::{AppWindow, Recap, Toast};
    use slint::ComponentHandle;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::time::Duration;
    use uuid::Uuid;

    #[test]
    fn short_failed_sessions_explain_the_exit_without_a_recap() {
        let message = quick_failure(Some(-42), 0, false, false).unwrap();
        assert!(message.contains("-42") && message.contains("Check"));
        assert!(quick_failure(Some(1), 14, false, true)
            .unwrap()
            .contains("Auto-relaunch stopped"));
        assert!(quick_failure(Some(1), 15, false, false).is_none());
        assert!(quick_failure(Some(0), 0, false, false).is_none());
        assert!(quick_failure(None, 0, false, false).is_none());
        assert!(quick_failure(Some(1), 0, true, false).is_none());
    }

    #[test]
    fn pending_stop_is_single_and_wait_cancellation_never_sends_terminate() {
        let (stop, commands) = std::sync::mpsc::channel();
        let mut running = Running {
            game_id: Uuid::new_v4(),
            ticket: Uuid::new_v4(),
            phase: LaunchPhase::Waiting,
            stop,
            can_stop: true,
            restore_rotation: Some(90),
        };
        assert!(request_stop(&mut running));
        assert_eq!(commands.try_recv().unwrap(), Stop::CancelWait);
        assert_eq!(running.phase, LaunchPhase::Stopping);
        assert_eq!(running.restore_rotation, Some(90));
        assert!(!request_stop(&mut running));
        assert!(commands.try_recv().is_err());
        running.phase = LaunchPhase::Playing;
        running.can_stop = false;
        assert!(!request_stop(&mut running));
        running.can_stop = true;
        assert!(request_stop(&mut running));
        assert_eq!(commands.try_recv().unwrap(), Stop::Terminate);
    }

    #[test]
    fn config_and_disconnected_watchers_do_not_enter_stopping() {
        let (stop, commands) = std::sync::mpsc::channel();
        let mut running = Running {
            game_id: Uuid::new_v4(),
            ticket: Uuid::new_v4(),
            phase: LaunchPhase::Config,
            stop,
            can_stop: true,
            restore_rotation: None,
        };
        assert!(!request_stop(&mut running));
        assert_eq!(running.phase, LaunchPhase::Config);
        drop(commands);
        running.phase = LaunchPhase::Playing;
        assert!(!request_stop(&mut running));
        assert_eq!(running.phase, LaunchPhase::Playing);
    }

    #[test]
    fn stale_retry_cannot_launch_or_consume_a_new_retry_for_the_same_game() {
        let (old, new) = (Uuid::new_v4(), Uuid::new_v4());
        let mut retry = Relaunch::default();
        assert!(!take_retry(&mut retry, old));
        retry.pending = Some(new);
        assert!(!take_retry(&mut retry, old));
        assert!(take_retry(&mut retry, new));
        assert!(!take_retry(&mut retry, new));
    }

    fn game(id: Uuid) -> GameEntry {
        GameEntry {
            id,
            ..Default::default()
        }
    }

    #[test]
    fn exit_callbacks_find_their_game_by_id_after_the_library_changes() {
        let (a, b, c) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        // `b` launched from index 1 of [a, b, c]; `a` was removed while it ran,
        // so index 1 now names `c` and only the id still finds `b`.
        let launched = b.to_string();
        let games = vec![game(b), game(c)];
        let id = parse_id(&launched).expect("round-trips");
        assert_eq!(index_of(&games, id), Some(0));
        assert_eq!(index_of(&games, a), None);
        assert_eq!(index_of(&[game(c)], id), None, "removed while running");
        assert_eq!(parse_id(""), None);
        assert_eq!(parse_id("not-a-uuid"), None);
    }

    fn stats(launches: u32, play: u64, longest: u64) -> GameStats {
        GameStats {
            launch_count: launches,
            play_seconds: play,
            longest_session: longest,
            ..Default::default()
        }
    }

    fn recap_app(completed: Uuid) -> (AppWindow, State, Rc<Cell<Option<Uuid>>>) {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let mut cfg = Config::default();
        cfg.library.games = vec![
            GameEntry {
                name: "Zulu".into(),
                generic: true,
                exe: String::new(),
                ..game(completed)
            },
            GameEntry {
                name: "Alpha".into(),
                generic: true,
                exe: String::new(),
                favorite: true,
                ..game(Uuid::new_v4())
            },
        ];
        let rows: Vec<_> = cfg
            .library
            .games
            .iter()
            .map(|g| to_ui_game_no_art(&cfg, g))
            .collect();
        let st = State::with_volume(cfg, marquee_asio_shared::SharedSettings::inert(), None);
        st.view.games.set_vec(rows);
        st.view.rebuild();
        app.set_games(slint::ModelRc::from(st.view.model.clone()));
        crate::wiring::games::install(&app, &st);
        super::install(&app, &st);

        // Inspect the normal validated request without ever starting preparation.
        let launched = Rc::new(Cell::new(None));
        let seen = launched.clone();
        let weak = app.as_weak();
        let state = st.clone();
        app.on_launch(move || {
            let app = weak.upgrade().unwrap();
            let source = focused_game_index(&app, &state.view).unwrap();
            let request = super::preparation::request(&app, &state, source, false).unwrap();
            seen.set(Some(request.game.id));
        });
        super::show_recap(
            &app,
            completed.to_string().into(),
            "Zulu",
            &GameStats::default(),
            &GameStats {
                last_session: 30,
                ..Default::default()
            },
            vec![],
            "",
        );
        (app, st, launched)
    }

    #[test]
    fn controller_replay_reveals_the_completed_game_in_the_current_sort() {
        let completed = Uuid::new_v4();
        let (app, st, launched) = recap_app(completed);
        st.view.sort_mode.set(SortMode::Recent);
        app.invoke_filter_chip("fav".into());
        app.set_search_text("Alpha".into());
        app.invoke_search_changed();
        assert_eq!(focused_game_index(&app, &st.view), Some(1));
        let pad = Origin {
            pad: Some("test".into()),
            vertical: true,
        };
        apply_action(&app, Action::NavRight, &pad);
        apply_action(&app, Action::Launch, &pad);
        assert_eq!(launched.get(), Some(completed));
        assert_eq!(app.get_focused_index(), 1);
        assert!(!app.get_filter_active());
        assert!(app.get_search_text().is_empty());
        assert!(!app.global::<Recap>().get_shown());
    }

    #[test]
    fn replay_restores_focus_and_keeps_a_matching_search() {
        let completed = Uuid::new_v4();
        let (app, _st, launched) = recap_app(completed);
        app.set_search_text("L".into()); // Both games match.
        app.invoke_search_changed();
        app.set_focused_index(1);
        app.global::<Recap>().invoke_play_again();
        assert_eq!(launched.get(), Some(completed));
        assert_eq!(app.get_search_text(), "L");
    }

    #[test]
    fn replay_accounts_for_a_marquee_query_before_search_changed_runs() {
        let completed = Uuid::new_v4();
        let (app, st, launched) = recap_app(completed);
        app.set_search_text("Alpha".into());
        app.global::<Recap>().invoke_play_again();
        app.invoke_search_changed();
        assert_eq!(launched.get(), Some(completed));
        assert_eq!(focused_game_index(&app, &st.view), Some(0));
    }

    #[test]
    fn replay_never_launches_a_same_name_replacement_at_the_old_index() {
        let completed = Uuid::new_v4();
        let (app, st, launched) = recap_app(completed);
        st.cfg.borrow_mut().library.games[0].id = Uuid::new_v4();
        app.global::<Recap>().invoke_play_again();
        assert_eq!(launched.get(), None);
        assert!(!app.global::<Recap>().get_shown());
        assert!(app
            .global::<Toast>()
            .get_msg()
            .contains("no longer in the library"));
    }

    #[test]
    fn recap_flags_a_beaten_longest_session() {
        let n = recap_notes(&stats(3, 1000, 600), &stats(3, 1900, 900), 900);
        assert!(n.new_record);
    }

    #[test]
    fn recap_first_session_is_not_a_record() {
        let n = recap_notes(&stats(1, 0, 0), &stats(1, 300, 300), 300);
        assert!(!n.new_record);
    }

    #[test]
    fn recap_names_the_largest_playtime_mark_crossed() {
        // 4h59m -> 10h01m crosses both 5h and 10h; the bigger one wins.
        let n = recap_notes(&stats(7, 17_940, 0), &stats(7, 36_060, 0), 18_120);
        assert_eq!(n.milestone, "10 hours played");
        assert_eq!(n.next_milestone, "14h 59m to 25 hours");
    }

    #[test]
    fn recap_counts_a_play_milestone() {
        let n = recap_notes(&stats(25, 600, 50), &stats(25, 700, 100), 100);
        assert_eq!(
            n,
            RecapNotes {
                new_record: true,
                milestone: "25 plays".to_string(),
                next_milestone: "48m to 1 hour".to_string(),
            }
        );
    }

    #[test]
    fn recap_past_the_last_mark_has_no_next() {
        let n = recap_notes(&stats(2, 3_700_000, 0), &stats(2, 3_700_100, 100), 100);
        assert_eq!(n.next_milestone, "—");
    }

    #[test]
    fn short_duration_matches_the_ui_format() {
        assert_eq!(short_duration(30), "<1m");
        assert_eq!(short_duration(125), "2m");
        assert_eq!(short_duration(3_725), "1h 2m");
    }

    #[test]
    fn crash_relaunches_with_backoff() {
        assert_eq!(
            should_relaunch(true, Some(1), 10, false, 0),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            should_relaunch(true, Some(1), 10, false, 1),
            Some(Duration::from_secs(4))
        );
    }

    #[test]
    fn clean_exit_does_not_relaunch() {
        assert_eq!(should_relaunch(true, Some(0), 10, false, 0), None);
    }

    #[test]
    fn three_strike_gives_up() {
        assert_eq!(should_relaunch(true, Some(1), 10, false, 3), None);
    }

    #[test]
    fn disabled_never_relaunches() {
        assert_eq!(should_relaunch(false, Some(1), 10, false, 0), None);
    }

    #[test]
    fn image_watch_exit_never_relaunches() {
        assert_eq!(should_relaunch(true, None, 10, true, 0), None);
    }

    #[test]
    fn long_session_resets_attempt_count() {
        // 3 prior attempts but a long session → treated as fresh, relaunches
        assert_eq!(
            should_relaunch(true, Some(1), 400, false, 3),
            Some(Duration::from_secs(2))
        );
    }
}
