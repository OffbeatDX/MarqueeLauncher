//! Settings-panel wiring for the Marquee ASIO audio section: device pickers,
//! buffer size, the elevated register/unregister flow, and keeping an already
//! registered driver on this build's version ([`auto_update_driver`]).
//!
//! Selection callbacks re-enumerate endpoints to map the picked index back to an
//! endpoint id — the list is tiny and selections are rare, and it avoids holding
//! a stale device snapshot between opens.
//!
//! # Sharing with the tray app
//!
//! Everything here writes `AsioSettings`, not the launcher's own `settings.json`
//! — the standalone tray app edits the same values and can't see a portable
//! config dir. [`install`] therefore also returns a timer that watches for the
//! tray's changes and mirrors them into the panel, which is why it is the one
//! wiring module whose return value has to be kept alive.

use crate::state::State;
use crate::ui_model::toast;
use crate::{asio_reg, audiodev, ui_model, AppWindow, Audio, ToastKind};
use slint::ComponentHandle;

/// How often to check `asio-settings.json` for changes made by the tray app.
/// A `stat` in the common case; a second of lag on a fader the user isn't
/// looking at is not worth polling harder for.
const WATCH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1000);

/// How often to re-read the registry for registration changes, and the driver's
/// status file for its last-session line. Costlier than the settings stat, and
/// only visible while the Settings panel is open, so it runs at a third of the
/// rate and only then.
#[cfg(windows)]
const REG_REFRESH_EVERY: u32 = 3;

/// How often to retry a driver update that had to wait for a game to let go
/// of the driver files.
#[cfg(windows)]
const UPDATE_RETRY_EVERY: u32 = 10;

#[cfg(windows)]
thread_local! {
    /// A background driver update is running.
    static UPDATE_IN_FLIGHT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The last update attempt was deferred (driver in use); retry it.
    static UPDATE_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Bring an already-registered driver up to this build's version, on a worker
/// thread. No elevation involved (see `marquee_asio_admin::reg::auto_update`);
/// a driver that isn't registered is left alone.
#[cfg(windows)]
pub(crate) fn auto_update_driver(app: &AppWindow) {
    if UPDATE_IN_FLIGHT.with(|f| f.replace(true)) {
        return;
    }
    let aw = app.as_weak();
    std::thread::spawn(move || {
        let result = asio_reg::auto_update();
        let _ = slint::invoke_from_event_loop(move || {
            UPDATE_IN_FLIGHT.with(|f| f.set(false));
            if let Some(app) = aw.upgrade() {
                report_update(&app, result);
            }
        });
    });
}

/// Update the driver right now, on this thread: a game about to launch must
/// load this build's driver, not the one from before an app update.
#[cfg(windows)]
pub(crate) fn auto_update_driver_now(app: &AppWindow) {
    if UPDATE_IN_FLIGHT.with(|f| f.get()) {
        return;
    }
    report_update(app, asio_reg::auto_update());
}

/// Marquee ASIO is a Windows driver: nothing to keep up to date elsewhere.
#[cfg(not(windows))]
pub(crate) fn auto_update_driver(_app: &AppWindow) {}

#[cfg(not(windows))]
pub(crate) fn auto_update_driver_now(_app: &AppWindow) {}

#[cfg(windows)]
fn report_update(app: &AppWindow, result: asio_reg::AutoUpdate) {
    UPDATE_DEFERRED.with(|d| d.set(result == asio_reg::AutoUpdate::Deferred));
    match result {
        asio_reg::AutoUpdate::Updated => {
            toast(app, ToastKind::Success, "Marquee ASIO driver updated")
        }
        asio_reg::AutoUpdate::Failed(e) => toast(
            app,
            ToastKind::Error,
            format!("Couldn't update Marquee ASIO driver: {e}"),
        ),
        _ => {}
    }
    ui_model::refresh_asio_reg_status(app);
}

pub(crate) fn install(app: &AppWindow, st: &State) -> slint::Timer {
    let State { volume, asio, .. } = st;

    // Volume sliders. These write through to the shared block so a running game
    // follows them live; the marquee screen has the same pair
    // (wiring/second_screen.rs), and so does the tray app.
    for output in [true, false] {
        let app_weak = app.as_weak();
        let volume = volume.clone();
        let asio = asio.clone();
        let handler = move |v: i32| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let v = crate::state::set_volume(&asio, &volume, output, v);
            if output {
                app.global::<Audio>().set_output_volume(v);
            } else {
                app.global::<Audio>().set_loopback_volume(v);
            }
        };
        if output {
            app.global::<Audio>().on_output_volume_changed(handler);
        } else {
            app.global::<Audio>().on_loopback_volume_changed(handler);
        }
    }

    {
        let app_weak = app.as_weak();
        let asio = asio.clone();
        app.global::<Audio>().on_mirror_selected(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let id = audiodev::id_at(&audiodev::snapshot(), i);
            let next = asio.set(|a| {
                a.mirror_enabled = i > 0 && !id.is_empty();
                a.mirror_device_id = id.clone();
            });
            ui_model::apply_audio(&app, &next);
        });
    }

    {
        let app_weak = app.as_weak();
        let asio = asio.clone();
        app.global::<Audio>().on_driver_selected(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let name = asio_reg::list_downstream_drivers()
                .get(i.max(0) as usize)
                .cloned()
                .unwrap_or_default();
            asio.set(|a| a.output_asio_driver = name.clone());
            app.global::<Audio>().set_driver_index(i);
        });
    }

    {
        let app_weak = app.as_weak();
        let asio = asio.clone();
        app.global::<Audio>().on_buffer_selected(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let frames: u32 = marquee_asio_shared::BUFFER_CHOICES
                .get(i.max(0) as usize)
                .copied()
                .unwrap_or(0);
            asio.set(|a| a.buffer_frames = frames);
            app.global::<Audio>().set_buffer_index(i.max(0));
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<Audio>()
            .on_install(move || run_reg_action(&app_weak, true));
    }
    {
        let app_weak = app.as_weak();
        app.global::<Audio>()
            .on_uninstall(move || run_reg_action(&app_weak, false));
    }

    // The driver's log level is deliberately *not* re-synced from
    // settings.json here. It is seeded from it once, by the migration, and
    // owned by AsioSettings afterwards — the launcher has no UI for it, the
    // tray app does, and syncing on every start would stomp what the tray set.

    // An app update may have shipped a newer driver than the registered one.
    auto_update_driver(app);

    watch_timer(app, st)
}

/// Watch for changes the *tray app* made and mirror them into the panel, and
/// surface any failure to write our own.
///
/// This can't ride the second-screen poll in `wiring/second_screen.rs`: that
/// tick only reaches its volume re-read when a second monitor is attached, so
/// on a single-monitor setup the launcher would never notice the tray at all.
fn watch_timer(app: &AppWindow, st: &State) -> slint::Timer {
    let timer = slint::Timer::default();
    let app_weak = app.as_weak();
    let asio = st.asio.clone();
    #[cfg(windows)]
    let ticks = std::cell::Cell::new(0u32);
    timer.start(slint::TimerMode::Repeated, WATCH_INTERVAL, move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };

        if let Some(e) = asio.take_error() {
            toast(&app, ToastKind::Error, e);
        }
        // The launcher's own config writes fail on the writer thread too;
        // this tick is the always-running one, so report them from here.
        for e in crate::config::take_save_failures() {
            toast(&app, ToastKind::Error, e);
        }

        #[cfg(windows)]
        {
            let n = ticks.get().wrapping_add(1);
            ticks.set(n);
            driver_tick(&app, &asio, n);
        }
    });
    timer
}

/// The Windows half of the watch tick: the tray's settings changes, the
/// registration state, and a deferred driver update. No driver exists
/// elsewhere, so there is nothing to mirror, watch or retry.
#[cfg(windows)]
fn driver_tick(app: &AppWindow, asio: &marquee_asio_shared::SharedSettings, n: u32) {
    if let Some(next) = asio.poll() {
        // Refresh displayed settings without reapplying an old live gain.
        // Peer UI changes already reached the live block. Replaying a
        // debounced disk snapshot here could roll back a newer live drag.
        ui_model::apply_audio(app, &next);
        return; // apply_audio already refreshed the registration state
    }

    // Registration is machine-global, so the tray can register or
    // unregister behind our back. Only observable in the panel, and a
    // registry read plus a file read is more than the settings stat above.
    if n.is_multiple_of(REG_REFRESH_EVERY) && app.get_settings_open() {
        ui_model::refresh_asio_reg_status(app);
    }
    // Our own game has the driver loaded; nothing to retry until it exits.
    if n.is_multiple_of(UPDATE_RETRY_EVERY)
        && !app.get_running()
        && UPDATE_DEFERRED.with(|d| d.get())
    {
        auto_update_driver(app);
    }
}

/// Run (un)registration on a worker thread — in-process when the launcher is
/// already elevated, otherwise via the elevated self-relaunch — then refresh the
/// panel state and toast the outcome.
fn run_reg_action(app_weak: &slint::Weak<AppWindow>, register: bool) {
    let Some(app) = app_weak.upgrade() else {
        return;
    };
    if app.global::<Audio>().get_reg_busy() {
        return;
    }
    app.global::<Audio>().set_reg_busy(true);
    let aw = app.as_weak();
    std::thread::spawn(move || {
        let result = if crate::launch::is_elevated() {
            let r = if register {
                asio_reg::register_driver()
            } else {
                asio_reg::unregister_driver()
            };
            match r {
                Ok(()) => Ok(asio_reg::RegResult {
                    ok: true,
                    registered: register,
                    message: if register {
                        "Marquee ASIO driver installed".into()
                    } else {
                        "Marquee ASIO driver uninstalled".into()
                    },
                }),
                Err(e) => Err(e),
            }
        } else {
            asio_reg::request_elevated(register)
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(app) = aw.upgrade() else { return };
            app.global::<Audio>().set_reg_busy(false);
            ui_model::refresh_asio_reg_status(&app);
            match result {
                Ok(r) if r.ok => toast(&app, ToastKind::Success, r.message),
                Ok(r) => toast(&app, ToastKind::Error, r.message),
                Err(e) => toast(&app, ToastKind::Error, e),
            }
        });
    });
}
