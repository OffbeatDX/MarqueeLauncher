//! One cancellable handoff shared by normal, configuration and retry launches.
use crate::state::State;
use crate::ui_model::{audio, focused_game_index, overlay_open, toast};
use crate::{
    config, launch, AppWindow, Attract, GuardedAction, Kiosk, Nav, Prefs, QuickBind, Recap,
    Selection, ToastKind,
};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Weak};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(10);

struct Pending {
    app: slint::Weak<AppWindow>,
    _timer: slint::Timer,
    cancelled: Arc<AtomicBool>,
}

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    // A blocked filesystem call cannot be interrupted. Keep the reservation
    // until the worker actually returns, even if its UI timer was cancelled.
    static FLIGHT: RefCell<Weak<AtomicBool>> = const { RefCell::new(Weak::new()) };
}

pub(crate) fn preparing() -> bool {
    FLIGHT.with(|flight| flight.borrow().strong_count() != 0)
}

fn reserve() -> Option<Arc<AtomicBool>> {
    if preparing() {
        return None;
    }
    let token = Arc::new(AtomicBool::new(false));
    FLIGHT.with(|flight| flight.replace(Arc::downgrade(&token)));
    Some(token)
}

pub(super) fn cancel() -> bool {
    let Some(pending) = PENDING.with(RefCell::take) else {
        return false;
    };
    pending.cancelled.store(true, Ordering::Release);
    if let Some(app) = pending.app.upgrade() {
        app.set_preparing(false);
        app.invoke_mirror_changed();
    }
    true
}

fn blocked(app: &AppWindow) -> bool {
    let prefs = app.global::<Prefs>();
    app.get_running()
        || overlay_open(app)
        || prefs.get_spice_updating()
        || app.global::<Recap>().get_shown()
        || app.global::<Selection>().get_confirm_open()
        || app.global::<QuickBind>().get_open()
        || app.global::<Nav>().get_popup_count() > 0
        || app.global::<Attract>().get_swallow()
        || app.global::<Attract>().get_on()
}

pub(super) fn request(
    app: &AppWindow,
    st: &State,
    idx: usize,
    config_mode: bool,
) -> Option<launch::Request> {
    validated_request(app, st, idx, config_mode, true)
}

pub(super) fn retry_request(app: &AppWindow, st: &State, idx: usize) -> Option<launch::Request> {
    validated_request(app, st, idx, false, false)
}

fn validated_request(
    app: &AppWindow,
    st: &State,
    idx: usize,
    config_mode: bool,
    interactive: bool,
) -> Option<launch::Request> {
    if blocked(app) || preparing() || focused_game_index(app, &st.view) != Some(idx) {
        return None;
    }
    let request = {
        let cfg = st.cfg.borrow();
        let game = cfg.library.games.get(idx)?;
        launch::Request {
            game: game.clone(),
            server: cfg.server_of(game.server_id).cloned().unwrap_or_default(),
            config_mode,
            libraries: cfg.settings.steam_libraries.clone(),
        }
    };
    if !crate::platform::HAS_ARCADE && (request.game.is_spice() || request.game.segatools) {
        toast(
            app,
            ToastKind::Error,
            "spice2x and segatools games require Windows",
        );
        return None;
    }
    if let Err(message) = request.validate() {
        if !interactive || app.global::<Kiosk>().get_has_pin() {
            toast(app, ToastKind::Error, message);
            return None;
        }
        let no_server = request.game.is_spice()
            && !st.cfg.borrow().library.servers.iter().any(|s| !s.segatools);
        if no_server {
            toast(
                app,
                ToastKind::Error,
                "Add a spice2x server, then select it in Edit Game.",
            );
            app.global::<Kiosk>()
                .invoke_guarded(GuardedAction::AddServer);
        } else {
            toast(app, ToastKind::Error, message);
            app.global::<Kiosk>().invoke_guarded(GuardedAction::Edit);
        }
        return None;
    }
    Some(request)
}

fn current(app: &AppWindow, st: &State, request: &launch::Request) -> bool {
    if blocked(app)
        || st
            .pid_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    {
        return false;
    }
    let Some(idx) = focused_game_index(app, &st.view) else {
        return false;
    };
    let cfg = st.cfg.borrow();
    let Some(game) = cfg.library.games.get(idx) else {
        return false;
    };
    request.matches(
        game,
        cfg.server_of(game.server_id).unwrap_or(&Default::default()),
        &cfg.settings.steam_libraries,
    )
}

/// A late UI tick must consume an already available result, including errors.
/// Hold a successful plan while an independent driver update finishes.
fn poll<T>(
    rx: &mpsc::Receiver<Result<T, String>>,
    ready: &mut Option<T>,
    driver_updating: bool,
    elapsed: Duration,
) -> Option<Result<T, String>> {
    if ready.is_none() {
        match rx.try_recv() {
            Ok(Ok(plan)) => *ready = Some(plan),
            Ok(Err(e)) => return Some(Err(e)),
            Err(mpsc::TryRecvError::Disconnected) => {
                return Some(Err("Launch preparation stopped unexpectedly.".into()))
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    if !driver_updating {
        if let Some(plan) = ready.take() {
            return Some(Ok(plan));
        }
    }
    (elapsed >= TIMEOUT).then(|| {
        Err(if driver_updating {
            "The ASIO driver update is still running. Please retry when it finishes.".into()
        } else {
            "Launch preparation timed out. Check the game folder and retry.".into()
        })
    })
}

/// Only games explicitly routed through our driver need a fresh handoff.
/// Use the same tokenisation as the actual command, including quoted names.
fn uses_marquee_asio(game: &config::GameEntry, config_mode: bool) -> bool {
    if config_mode || !game.is_spice() {
        return false;
    }
    let args = launch::tokenize_args(&game.args);
    let selects = |flag: &str, value: &str| {
        matches!(
            flag.to_ascii_lowercase().as_str(),
            "-iidxasio" | "-sdvxasio"
        ) && value.eq_ignore_ascii_case(marquee_asio_shared::DRIVER_NAME)
    };
    args.windows(2).any(|pair| selects(&pair[0], &pair[1]))
        || args.iter().any(|arg| {
            arg.split_once('=')
                .is_some_and(|(flag, value)| selects(flag, value))
        })
}

pub(super) fn begin(
    app: &AppWindow,
    weak: &slint::Weak<AppWindow>,
    st: &State,
    request: launch::Request,
) {
    if !current(app, st, &request) {
        toast(
            app,
            ToastKind::Info,
            "Game or selection changed. Launch cancelled.",
        );
        return;
    }
    let Some(cancelled) = reserve() else { return };
    let write_audio = crate::platform::HAS_ASIO
        && !audio::is_headless(app)
        && uses_marquee_asio(&request.game, request.config_mode);
    if write_audio {
        crate::wiring::asio::auto_update_driver(app);
    }
    let asio = st.asio.clone();
    let (tx, rx) = mpsc::channel();
    let worker = cancelled.clone();
    let inputs = request.clone();
    if let Err(e) = std::thread::Builder::new()
        .name("launch-prep".into())
        .spawn(move || {
            let prepare = || {
                config::flush_saves();
                let plan = launch::preflight(inputs, &worker)?;
                if write_audio {
                    asio.flush_checked()
                        .map_err(|e| format!("Couldn't save ASIO settings: {e}"))?;
                    if worker.load(Ordering::Acquire) {
                        return Err("Launch cancelled".into());
                    }
                    let _ = asio.poll();
                    if worker.load(Ordering::Acquire) {
                        return Err("Launch cancelled".into());
                    }
                    launch::write_asio_config(&asio.get(), plan.game())?;
                }
                Ok(plan)
            };
            let _ = tx.send(prepare());
        })
    {
        toast(
            app,
            ToastKind::Error,
            format!("Couldn't prepare launch: {e}"),
        );
        return;
    }
    let timer = slint::Timer::default();
    let st = st.clone();
    let weak = weak.clone();
    let token = cancelled.clone();
    let started = Instant::now();
    let mut ready = None;
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(20),
        move || {
            // A tick can already be queued when Stop drops the timer.
            if token.load(Ordering::Acquire) {
                return;
            }
            let Some(app) = weak.upgrade() else {
                cancel();
                return;
            };
            if !current(&app, &st, &request) {
                cancel();
                toast(
                    &app,
                    ToastKind::Info,
                    "Game or selection changed. Launch cancelled.",
                );
                return;
            }
            let driver = write_audio && crate::wiring::asio::driver_updating();
            let Some(result) = poll(&rx, &mut ready, driver, started.elapsed()) else {
                return;
            };
            cancel();
            match result {
                Ok(plan) if current(&app, &st, &request) => {
                    super::launch_prepared(&app, &weak, &st, &request, plan)
                }
                Ok(_) => {}
                Err(e) => toast(&app, ToastKind::Error, e),
            }
        },
    );
    PENDING.with(|slot| {
        slot.replace(Some(Pending {
            app: app.as_weak(),
            _timer: timer,
            cancelled,
        }))
    });
    app.set_preparing(true);
    app.invoke_mirror_changed();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_game_selecting_marquee_asio_depends_on_driver_preparation() {
        let mut game = config::GameEntry::default();
        assert!(!uses_marquee_asio(&game, false));
        for args in [
            r#"-iidxsounddevice asio -iidxasio "Marquee ASIO""#,
            r#"-sdvxasio "marquee asio" -w"#,
            r#"-IIDXASIO="Marquee ASIO""#,
        ] {
            game.args = vec![args.into()];
            assert!(uses_marquee_asio(&game, false), "{args}");
            assert!(!uses_marquee_asio(&game, true));
        }
        for args in [
            "-iidxsounddevice asio",
            r#"-sdvxasio "Other ASIO""#,
            r#"-iidxasio "Marquee ASIO Pro""#,
            r#"-title "Marquee ASIO""#,
        ] {
            game.args = vec![args.into()];
            assert!(!uses_marquee_asio(&game, false), "{args}");
        }
        game.args = vec!["-sdvxasio".into(), r#""Marquee ASIO""#.into()];
        assert!(uses_marquee_asio(&game, false));
        game.generic = true;
        assert!(!uses_marquee_asio(&game, false));
    }

    #[test]
    fn stop_removes_the_visible_handoff_and_invalidates_queued_ticks() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let st = State::with_volume(
            config::Config::default(),
            marquee_asio_shared::SharedSettings::inert(),
            None,
        );
        super::super::install(&app, &st);
        let worker = reserve().unwrap();
        PENDING.with(|slot| {
            slot.replace(Some(Pending {
                app: app.as_weak(),
                _timer: slint::Timer::default(),
                cancelled: worker.clone(),
            }))
        });
        app.set_preparing(true);
        app.invoke_stop();
        assert!(!app.get_preparing());
        assert!(worker.load(Ordering::Acquire));
        assert!(!cancel());
        assert!(!app.get_running());
    }

    #[test]
    fn overlays_selection_and_in_place_edits_supersede_the_pending_launch() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let mut cfg = config::Config::default();
        for _ in 0..2 {
            cfg.library.games.push(config::GameEntry {
                id: uuid::Uuid::new_v4(),
                generic: true,
                ..Default::default()
            });
        }
        let st = State::with_volume(cfg, marquee_asio_shared::SharedSettings::inert(), None);
        *st.view.map.borrow_mut() = vec![0, 1];
        app.set_focused_index(0);
        let pending = request(&app, &st, 0, false).unwrap();
        assert!(current(&app, &st, &pending));
        app.set_focused_index(1);
        assert!(!current(&app, &st, &pending));
        app.set_focused_index(0);
        app.set_game_editor_open(true);
        assert!(!current(&app, &st, &pending));
        app.set_game_editor_open(false);
        app.global::<QuickBind>().set_open(true);
        assert!(!current(&app, &st, &pending));
        app.global::<QuickBind>().set_open(false);
        assert!(current(&app, &st, &pending));
        st.cfg.borrow_mut().library.games[0].exe = "changed.exe".into();
        assert!(!current(&app, &st, &pending));
    }

    #[test]
    fn late_ticks_take_ready_success_and_errors_before_timeout() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(7)).unwrap();
        assert_eq!(poll(&rx, &mut None, false, TIMEOUT), Some(Ok(7)));
        tx.send(Err("bad server".into())).unwrap();
        assert_eq!(
            poll(&rx, &mut None, true, TIMEOUT),
            Some(Err("bad server".into()))
        );
        assert!(poll(&rx, &mut None, false, TIMEOUT).unwrap().is_err());
    }

    #[test]
    fn driver_wait_keeps_a_ready_plan_after_worker_disconnect() {
        let (tx, rx) = mpsc::channel();
        tx.send(Ok(42)).unwrap();
        drop(tx);
        let mut ready = None;
        assert!(poll(&rx, &mut ready, true, Duration::ZERO).is_none());
        assert_eq!(poll(&rx, &mut ready, false, TIMEOUT), Some(Ok(42)));
        assert!(poll(&rx, &mut ready, false, Duration::ZERO)
            .unwrap()
            .is_err());
    }

    #[test]
    fn cancelled_worker_still_owns_its_slot_until_it_returns() {
        let ui = reserve().unwrap();
        let worker = ui.clone();
        ui.store(true, Ordering::Release);
        drop(ui);
        assert!(worker.load(Ordering::Acquire));
        assert!(reserve().is_none());
        drop(worker);
        let next = reserve().unwrap();
        assert!(!next.load(Ordering::Acquire));
    }
}
