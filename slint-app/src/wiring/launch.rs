use crate::config::{self, GameEntry, GameStats};
use crate::state::{Running, State};
use crate::ui_model::*;
use crate::{launch, updater, AppWindow, Prefs, Recap, ToastKind};
use slint::{ComponentHandle, Model};
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

thread_local! {
    /// The game (and config_mode) chosen when the async spice update started,
    /// carried to the launch_now handoff. By id, not focus: keyboard, mouse and
    /// the second screen can all move focus while the update runs.
    static PENDING_LAUNCH: Cell<Option<(Uuid, bool)>> = const { Cell::new(None) };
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
            app.global::<Prefs>().set_spice_updating(false);
            app.global::<Prefs>().set_spice_downloading(false);
            app.global::<Prefs>().set_spice_progress(0.0);
            let Some((id, config_mode)) = PENDING_LAUNCH.with(Cell::take) else {
                return;
            };
            // Gone if it was deleted while the update ran.
            let idx = index_of(&st.cfg.borrow().library.games, id);
            if let Some(idx) = idx {
                do_launch(&app, &app_weak, &st, config_mode, idx);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.on_record_playtime(move |id, secs| {
            // By id: the game may have been removed or the library reordered
            // while it ran, so the index it launched from can name another game.
            let Some(id) = parse_id(&id) else { return };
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
                    if !skip_recap && secs as u64 >= RECAP_MIN_SECS {
                        let heat = cfg.borrow().heat(Some(id), super::stats::HEAT_WEEKS);
                        show_recap(&app, &name, &before, &s, secs as u64, heat, &exit_note);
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
        app.on_stop(move || {
            relaunch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .user_stopped = true;
            let session = pid_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            let Some(r) = session else { return };
            r.cancel_watch.store(true, Ordering::Relaxed);
            // taskkill /T blocks until the whole process tree dies — do it off the event loop
            // so the UI doesn't freeze during stop, then report back on the loop.
            let app_weak = app_weak.clone();
            std::thread::spawn(move || {
                let result = launch::stop(r.pid, r.image.as_deref());
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(app) = app_weak.upgrade() else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            // Stopped from the marquee or the hotkey while the
                            // launcher was minimised: bring it back now rather
                            // than when the watcher notices the exit.
                            super::session::end(&app);
                            app.set_running(false);
                        }
                        Err(e) => toast(&app, ToastKind::Error, format!("Couldn't stop game: {e}")),
                    }
                });
            });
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
            let user_stopped = r.user_stopped;
            r.user_stopped = false;
            let same = r.game_id == Some(game_id);
            let attempts = if !same || secs > 300 { 0 } else { r.attempts };
            let crash = enabled && !user_stopped && !via_image && code.is_some_and(|c| c != 0);

            match should_relaunch(enabled, user_stopped, code, secs, via_image, attempts) {
                Some(delay) => {
                    // It's going straight back in: no recap for the crashed run.
                    RELAUNCH_SCHEDULED.with(|f| f.set(true));
                    PENDING_EXIT_NOTE.with(|n| n.borrow_mut().clear());
                    app.global::<Recap>().set_shown(false);
                    r.game_id = Some(game_id);
                    r.attempts = attempts + 1;
                    let attempt_no = attempts + 1;
                    drop(r);
                    let aw = app.as_weak();
                    let st = st.clone();
                    slint::Timer::single_shot(delay, move || {
                        let Some(app) = aw.upgrade() else { return };
                        // Straight to do_launch, by id: launch_now only completes
                        // a pending spice-update handoff (it does nothing without
                        // one), and the library may have changed during the delay.
                        // No update check either: the game was running seconds ago.
                        if app.global::<Prefs>().get_spice_updating() {
                            return;
                        }
                        let Some(src) = index_of(&st.cfg.borrow().library.games, game_id) else {
                            return;
                        };
                        // The now-playing card shows the focused game.
                        if let Some(pos) = st.view.display_of(src) {
                            app.set_focused_index(pos);
                        }
                        do_launch(&app, &aw, &st, false, src);
                    });
                    toast(
                        &app,
                        ToastKind::Info,
                        format!("Game crashed — relaunching ({attempt_no}/3)…"),
                    );
                }
                None => {
                    RELAUNCH_SCHEDULED.with(|f| f.set(false));
                    let note = code
                        .filter(|&c| c != 0 && !user_stopped && !via_image)
                        .map(|c| format!("Exited with code {c}"))
                        .unwrap_or_default();
                    PENDING_EXIT_NOTE.with(|n| *n.borrow_mut() = note);
                    let gave_up = crash && attempts >= 3;
                    r.game_id = None;
                    r.attempts = 0;
                    drop(r);
                    if gave_up {
                        toast(
                            &app,
                            ToastKind::Error,
                            "Game crashed 3 times — auto-relaunch stopped",
                        );
                    }
                }
            }
        });
    }
}

/// Sessions shorter than this get no recap: they're usually a launch that
/// failed or was backed out of, and a card about them is noise.
const RECAP_MIN_SECS: u64 = 15;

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
    name: &str,
    before: &GameStats,
    after: &GameStats,
    secs: u64,
    heat: Vec<i32>,
    exit_note: &str,
) {
    let clamp = |v: u64| v.min(i32::MAX as u64) as i32;
    let notes = recap_notes(before, after, secs);
    let r = app.global::<Recap>();
    r.set_game(name.into());
    r.set_session_secs(clamp(secs));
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

/// Decide whether a just-exited game should be relaunched, and after how long.
/// Pure so the crash heuristic can be unit-tested. `attempts` is the count of
/// consecutive auto-relaunches already made for this game (0 for the first).
fn should_relaunch(
    enabled: bool,
    user_stopped: bool,
    code: Option<i32>,
    secs: u64,
    via_image: bool,
    attempts: u32,
) -> Option<Duration> {
    if !enabled || user_stopped || via_image {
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
    let State {
        cfg,
        pid_state,
        view,
        ..
    } = st;
    if pid_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
        || app.global::<Prefs>().get_spice_updating()
    {
        if !app.get_running() && !app.global::<Prefs>().get_spice_updating() {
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
    if !crate::platform::HAS_ARCADE {
        let c = cfg.borrow();
        if let Some(g) = c.library.games.get(idx) {
            if g.is_spice() || g.segatools {
                toast(
                    app,
                    ToastKind::Error,
                    "spice2x and segatools games require Windows",
                );
                return;
            }
        }
    }
    let (do_update, folder, include_pre) = {
        let c = cfg.borrow();
        match c.library.games.get(idx) {
            Some(g)
                if c.settings.update_before_launch
                    && g.is_spice()
                    && g.auto_update
                    && !g.folder.trim().is_empty() =>
            {
                (true, g.folder.clone(), c.settings.include_pre_releases)
            }
            _ => (false, String::new(), false),
        }
    };

    if !do_update {
        do_launch(app, app_weak, st, config_mode, idx);
        return;
    }

    app.global::<Prefs>().set_spice_updating(true);
    app.global::<Prefs>().set_spice_downloading(false);
    app.global::<Prefs>().set_spice_progress(0.0);
    toast(app, ToastKind::Info, "Checking for spice2x updates…");
    let id = cfg.borrow().library.games[idx].id;
    PENDING_LAUNCH.with(|c| c.set(Some((id, config_mode))));
    let aw = app_weak.clone();
    std::thread::spawn(move || {
        let progress = progress_reporter(aw.clone());
        let warn = updater::update_spice(include_pre, config::append_log, progress)
            .and_then(|_| updater::sync_spice(std::path::Path::new(&folder)))
            .err();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(a) = aw.upgrade() {
                if let Some(e) = warn {
                    toast(&a, ToastKind::Error, format!("Update skipped: {e}"));
                }
                a.invoke_launch_now();
            }
        });
    });
}

pub(crate) fn do_launch(
    app: &AppWindow,
    app_weak: &slint::Weak<AppWindow>,
    st: &State,
    config_mode: bool,
    idx: usize,
) {
    let State {
        cfg,
        pid_state,
        can_stop,
        asio,
        ..
    } = st;
    if pid_state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some()
    {
        return;
    }

    // Force any pending debounced config writes to disk before handing the machine
    // to the game — a crashing/misbehaving title (or a mid-session power-cut) must
    // not lose committed edits. The ASIO settings debounce separately, and a fader
    // moved just before launch has to be in the handoff written below.
    config::flush_saves();
    asio.flush();

    let (game, server, restore_rotation) = {
        let c = cfg.borrow();
        let Some(game) = c.library.games.get(idx) else {
            return;
        };
        if config_mode && !game.is_spice() {
            return;
        }
        let server = c.server_of(game.server_id).cloned().unwrap_or_default();
        if game.is_spice() && server.url.trim().is_empty() {
            toast(
                app,
                ToastKind::Error,
                "Select a server for this game (Edit → Server)",
            );
            return;
        }

        let restore_rotation: Option<i32> = if config_mode {
            None
        } else {
            game.screen_rotation.and_then(|deg| {
                let prev = crate::display::current_rotation();
                crate::display::set_rotation(deg);
                prev
            })
        };
        if crate::platform::HAS_ASIO && game.is_spice() {
            super::asio::auto_update_driver_now(app);
            asio.flush();
            let _ = asio.poll();
            launch::write_asio_config(&asio.get(), game);
        }
        (game.clone(), server, restore_rotation)
    };

    let exit_app = app_weak.clone();
    let exit_id = game.id.to_string();
    let exit_pid = pid_state.clone();
    let exit_can_stop = can_stop.clone();
    if !config_mode {
        can_stop.store(true, Ordering::Relaxed);
        app.set_can_stop(true);
    }
    let elevated_launcher = launch::is_elevated();
    let elev_flag = can_stop.clone();
    let elev_app = app_weak.clone();
    let on_elevated = move || {
        if elevated_launcher {
            return;
        }
        elev_flag.store(false, Ordering::Relaxed);
        let elev_app = elev_app.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(app) = elev_app.upgrade() {
                app.set_can_stop(false);
            }
        });
    };

    // Touch goes to the main screen before the game process exists, so its
    // first frame already gets it; session::end sends it back. Not for
    // spice2x's config window, which is no session.
    if !config_mode {
        crate::touchroute::game_starting(game.touch_main);
    }

    let started = std::time::Instant::now();
    let cancel_watch = Arc::new(AtomicBool::new(false));
    let result = launch::launch_game(
        &game,
        &server,
        config_mode,
        cancel_watch.clone(),
        move |info: launch::ExitInfo| {
            if let Some(prev) = restore_rotation {
                crate::display::set_rotation(prev);
            }
            exit_can_stop.store(true, Ordering::Relaxed);
            let played_secs = started.elapsed().as_secs().min(i32::MAX as u64) as i32;
            let (code, has_code) = match info.code {
                Some(c) => (c, true),
                None => (0, false),
            };
            let via_image = info.via_image_watch;
            let exit_app = exit_app.clone();
            let exit_id = exit_id.clone();
            let _ = slint::invoke_from_event_loop(move || {
                // Cleared here, not on the watcher thread: a game that exits
                // instantly could otherwise clear it before do_launch has stored
                // it, leaving a stale session that blocks every later launch.
                *exit_pid
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                // Before the recap, whose chime may be the first sound back.
                crate::sound::game_ended();
                if let Some(app) = exit_app.upgrade() {
                    // Back in front before the recap or a crash relaunch's
                    // intro shows. Only display rotation is restored earlier,
                    // above, so the window comes back to the screen it left.
                    super::session::end(&app);
                    app.set_can_stop(true);
                    app.set_running(false);
                    if !config_mode {
                        app.invoke_relaunch_crashed(
                            exit_id.as_str().into(),
                            code,
                            has_code,
                            played_secs,
                            via_image,
                        );
                        app.invoke_record_playtime(exit_id.as_str().into(), played_secs);
                    }
                }
            });
        },
        on_elevated,
    );
    match result {
        Ok((pid, image)) => {
            *pid_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Running {
                pid,
                image,
                cancel_watch,
            });
            // The launch sound, then the launcher lets go of the audio device
            // (the game may want it exclusively) until the exit callback.
            crate::sound::game_started(!config_mode);
            if !config_mode {
                finish_save(Some(app), "stats", cfg.borrow_mut().record_launch(game.id));
                app.set_running(true);
                super::session::begin(app, started);
            } else {
                toast(app, ToastKind::Success, "Opened spice2x config");
            }
        }
        Err(e) => {
            if let Some(prev) = restore_rotation {
                crate::display::set_rotation(prev);
            }
            if !config_mode {
                crate::touchroute::game_ended();
            }
            toast(app, ToastKind::Error, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{index_of, parse_id, recap_notes, short_duration, should_relaunch, RecapNotes};
    use crate::config::{GameEntry, GameStats};
    use std::time::Duration;
    use uuid::Uuid;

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
            should_relaunch(true, false, Some(1), 10, false, 0),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            should_relaunch(true, false, Some(1), 10, false, 1),
            Some(Duration::from_secs(4))
        );
    }

    #[test]
    fn clean_exit_does_not_relaunch() {
        assert_eq!(should_relaunch(true, false, Some(0), 10, false, 0), None);
    }

    #[test]
    fn three_strike_gives_up() {
        assert_eq!(should_relaunch(true, false, Some(1), 10, false, 3), None);
    }

    #[test]
    fn stop_button_suppresses() {
        assert_eq!(should_relaunch(true, true, Some(1), 10, false, 0), None);
    }

    #[test]
    fn disabled_never_relaunches() {
        assert_eq!(should_relaunch(false, false, Some(1), 10, false, 0), None);
    }

    #[test]
    fn image_watch_exit_never_relaunches() {
        assert_eq!(should_relaunch(true, false, None, 10, true, 0), None);
    }

    #[test]
    fn long_session_resets_attempt_count() {
        // 3 prior attempts but a long session → treated as fresh, relaunches
        assert_eq!(
            should_relaunch(true, false, Some(1), 400, false, 3),
            Some(Duration::from_secs(2))
        );
    }
}
