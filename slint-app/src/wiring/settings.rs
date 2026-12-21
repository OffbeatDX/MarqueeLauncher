use super::persist::persist_settings;
use crate::config::{self, is_dark_theme, Config, Settings, THEME_DARK, THEME_LIGHT};
use crate::state::{SortMode, State};
use crate::ui_model::*;
use crate::{gamepad, AppWindow, Nav, PrefToggle, Prefs, Servers, Theme, Toast, ToastKind};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State {
        cfg,
        view,
        gp_shared,
        asio,
        volume,
        ..
    } = st;

    {
        let app_weak = app.as_weak();
        app.global::<Toast>().on_next(move || {
            if let Some(app) = app_weak.upgrade() {
                next_toast(&app);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<Nav>().on_settings_layout_changed(move || {
            if let Some(app) = app_weak.upgrade() {
                settings_layout_changed(&app);
            }
        });
    }

    let health_gen: Rc<Cell<i32>> = Rc::new(Cell::new(0));
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let health_gen = health_gen.clone();
        app.global::<Servers>().on_check(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let gen = health_gen.get().wrapping_add(1);
            health_gen.set(gen);
            let urls: Vec<String> = cfg
                .borrow()
                .library
                .servers
                .iter()
                .map(|s| s.url.clone())
                .collect();
            // A server never checked shows "checking" until its result lands; one
            // already checked keeps its last result meanwhile, so the periodic
            // re-check (app.slint) doesn't flicker the hero's status.
            let servers = app.global::<Servers>();
            let health = servers.get_health();
            let keep: Vec<i32> = (0..urls.len())
                .map(|i| match health.row_data(i) {
                    Some(h) if h > 0 => h,
                    _ => 0,
                })
                .collect();
            servers.set_health(ModelRc::from(Rc::new(VecModel::from(keep))));
            if servers.get_ping_ms().row_count() != urls.len() {
                servers.set_ping_ms(ModelRc::from(Rc::new(VecModel::from(vec![
                    0i32;
                    urls.len()
                ]))));
            }
            for (i, url) in urls.into_iter().enumerate() {
                let aw = app.as_weak();
                std::thread::spawn(move || {
                    let (status, ms) = match probe_server(&url) {
                        Some(d) => (1, d.as_millis().min(i32::MAX as u128) as i32),
                        None => (2, 0),
                    };
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(app) = aw.upgrade() {
                            app.global::<Servers>()
                                .invoke_health_result(gen, i as i32, status, ms);
                        }
                    });
                });
            }
        });
    }
    {
        let app_weak = app.as_weak();
        let health_gen = health_gen.clone();
        app.global::<Servers>()
            .on_health_result(move |gen, i, status, ms| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                if gen != health_gen.get() || i < 0 {
                    return;
                }
                let model = app.global::<Servers>().get_health();
                if (i as usize) < model.row_count() {
                    model.set_row_data(i as usize, status);
                }
                let ping = app.global::<Servers>().get_ping_ms();
                if (i as usize) < ping.row_count() {
                    ping.set_row_data(i as usize, ms);
                }
            });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Prefs>().on_theme_selected(move |i| {
            let name = if i == 1 { THEME_LIGHT } else { THEME_DARK };
            if let Some(app) = app_weak.upgrade() {
                persist_settings(Some(&app), &cfg, |c| c.settings.theme = name.to_string());
                app.global::<Theme>().set_dark(is_dark_theme(name));
                app.global::<Prefs>().set_theme_index(i);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Prefs>().on_zoom_selected(move |i| {
            let zoom = crate::zoom::CHOICES
                .get(i.max(0) as usize)
                .copied()
                .unwrap_or(0);
            if let Some(app) = app_weak.upgrade() {
                persist_settings(Some(&app), &cfg, |c| c.settings.ui_zoom = zoom);
                app.global::<Prefs>().set_zoom_index(i);
                crate::zoom::apply(&app, zoom);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        app.global::<Prefs>().on_sort_selected(move |i| {
            let mode = SortMode::from_index(i);
            view.sort_mode.set(mode);
            if let Some(app) = app_weak.upgrade() {
                let cur = focused_game_index(&app, &view);
                persist_settings(Some(&app), &cfg, |c| {
                    c.settings.sort_mode = mode.as_str().to_string()
                });
                app.global::<Prefs>().set_sort_index(i);
                if let Some(pos) = view.rebuild_keeping(cur) {
                    app.set_focused_index(pos);
                }
                crate::wiring::hero::invalidate_and_refresh(&app);
                app.set_migration_offer(config::needs_migration());
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Prefs>().on_toggled(move |key, val| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            match key {
                // Lives in the registry, not settings.json.
                PrefToggle::Autostart => {
                    match crate::autostart::set_enabled(crate::autostart::LAUNCHER_VALUE, val) {
                        Ok(()) => app.global::<Prefs>().set_autostart(val),
                        Err(e) => {
                            toast(
                                &app,
                                ToastKind::Error,
                                format!("Couldn't update startup setting: {e}"),
                            );
                            app.global::<Prefs>().set_autostart(!val);
                        }
                    }
                }
                PrefToggle::Fullscreen => set_fullscreen(&app, &cfg, val),
                // Hidden where it can't work; a stray toggle changes nothing.
                PrefToggle::TouchRouting if !crate::touchroute::available() => {
                    show_pref(&app, key, false)
                }
                _ => {
                    persist_settings(Some(&app), &cfg, |c| {
                        if let Some(flag) = pref_flag(&mut c.settings, key) {
                            *flag = val;
                        }
                    });
                    show_pref(&app, key, val);
                    // The second-screen poll owns the touch assignment and
                    // the marquee: run it now rather than at its next tick.
                    if matches!(key, PrefToggle::TouchRouting | PrefToggle::SecondScreen) {
                        app.invoke_mirror_changed();
                    }
                }
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Prefs>().on_monitor_selected(move |i| {
            let stored = if i <= 0 { -1 } else { i - 1 };
            if let Some(app) = app_weak.upgrade() {
                persist_settings(Some(&app), &cfg, |c| {
                    c.settings.second_screen_monitor = stored
                });
                app.global::<Prefs>().set_monitor_index(i.max(0));
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.on_toggle_fullscreen(move || {
            if let Some(app) = app_weak.upgrade() {
                set_fullscreen(&app, &cfg, !app.global::<Prefs>().get_fullscreen());
            }
        });
    }

    app.global::<Prefs>()
        .on_open_log(|| open_path(&config::log_path()));
    app.global::<Prefs>()
        .on_open_config(|| open_path(&config::config_dir()));
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let view = view.clone();
        let gp_shared = gp_shared.clone();
        let asio = asio.clone();
        let volume = volume.clone();
        app.global::<Prefs>().on_reload(move || {
            let Some(window) = app_weak.upgrade() else {
                return;
            };
            let prefs = window.global::<Prefs>();
            if window.get_running() || window.get_preparing() || prefs.get_spice_updating() {
                toast(
                    &window,
                    ToastKind::Info,
                    "Wait for the game or update to finish before reloading.",
                );
                return;
            }
            if let Err(e) = asio.flush_checked() {
                toast(&window, ToastKind::Error, format!("Reload cancelled. {e}"));
                return;
            }
            let mut loaded = match config::reload() {
                Ok(loaded) => loaded,
                Err(e) => {
                    log::error!("reload: {e}");
                    toast(&window, ToastKind::Error, e);
                    return;
                }
            };
            // Files that couldn't be loaded are shown below, as at startup.
            let problems = std::mem::take(&mut loaded.load_problems);
            crate::logging::set_level(&loaded.settings.log_level);
            let plan = sync_loaded_hotkey(&window, &mut loaded.settings, &cfg.borrow().settings);
            *cfg.borrow_mut() = loaded;
            // Reload means "re-read everything from disk", so take the ASIO
            // file too rather than waiting for the watch timer to notice, and
            // push the levels it holds to any running driver.
            asio.reload();
            crate::state::publish_volume(&asio, &volume);
            view.sort_mode
                .set(SortMode::from_str(&cfg.borrow().settings.sort_mode));
            view.search.borrow_mut().clear();
            window.set_search_text(Default::default());
            apply_config(&window, &view, &cfg.borrow(), &asio);
            reconcile_runtime(&window, plan);
            crate::ui_model::warm_covers(&window, &view, &cfg);
            crate::wiring::hero::invalidate_and_refresh(&window);
            window.set_migration_offer(config::needs_migration());
            {
                let mut s = gp_shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.profiles = gamepad::parse_profiles(&cfg.borrow().settings.bindings.controllers);
                s.reprime = true;
            }
            for problem in problems {
                toast(&window, ToastKind::Error, problem);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<Prefs>().on_open_spice2tux(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if let Err(e) = crate::spice2tux::open_gui(None) {
                toast(&app, ToastKind::Error, e);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let session = st.pid_state.clone();
        app.global::<Prefs>().on_update_spice(move || {
            if !crate::platform::HAS_SPICE_UPDATER {
                return;
            }
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if super::launch::preparing()
                || session
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some()
            {
                toast(
                    &app,
                    ToastKind::Info,
                    "Close the game or configuration window before updating.",
                );
                return;
            }
            if app.global::<Prefs>().get_spice_updating() {
                return;
            }
            // The headless harness stays offline: no release check, no sync
            // into game folders.
            if crate::ui_model::audio::is_headless(&app) {
                return;
            }
            let job = start_spice_update(&app, false);
            let include_pre = cfg.borrow().settings.include_pre_releases;
            let games = cfg.borrow().library.games.clone();
            let aw = app.as_weak();
            let progress = progress_reporter(aw.clone(), job.clone());
            let worker = job.clone();
            // `done` runs on the UI thread however the worker ended, including
            // a panic or a thread that never started, so the card always
            // leaves its busy state.
            super::spice_worker::spawn(
                move || worker.manual(include_pre, &games, progress),
                move |result| {
                    if let Some(app) = aw.upgrade() {
                        finish_manual_update(&app, &job, result);
                    }
                },
            );
        });
    }
}

/// A manual spice2x update ended. `result` is the worker's own, or the error
/// reported for a worker that panicked or could not be started. A job that was
/// cancelled or replaced meanwhile has already been finished and says nothing.
fn finish_manual_update(
    app: &AppWindow,
    job: &std::sync::Arc<crate::updater::SpiceUpdate>,
    result: Result<crate::updater::ManualUpdate, String>,
) {
    if !finish_spice_update(app, job) {
        return;
    }
    app.global::<Prefs>()
        .set_spice_version(config::cache_version().unwrap_or_default().into());
    let (kind, msg) = manual_update_toast(result);
    toast(app, kind, msg);
}

/// The toast for a finished manual update.
fn manual_update_toast(
    result: Result<crate::updater::ManualUpdate, String>,
) -> (ToastKind, String) {
    let crate::updater::ManualUpdate {
        changed,
        synced,
        errors,
    } = match result {
        Ok(update) => update,
        Err(e) => return (ToastKind::Error, format!("Update failed: {e}")),
    };
    let folders = if synced == 1 { "folder" } else { "folders" };
    if !errors.is_empty() {
        let detail = errors.join("; ");
        let msg = if changed {
            format!("spice2x updated · synced {synced} {folders} · errors: {detail}")
        } else if synced > 0 {
            format!("spice2x synced to {synced} {folders} · errors: {detail}")
        } else {
            format!("spice2x sync failed: {detail}")
        };
        (ToastKind::Error, msg)
    } else if changed {
        (
            ToastKind::Success,
            format!("spice2x updated · synced {synced} {folders}"),
        )
    } else if synced > 0 {
        (
            ToastKind::Success,
            format!("spice2x synced to {synced} {folders}"),
        )
    } else {
        (ToastKind::Info, "spice2x is up to date".to_string())
    }
}

/// What the running app is doing when a Reload lands.
#[derive(Clone, Copy, Debug)]
struct Live {
    /// There is a native window to act on. Not so in the headless harness,
    /// which never applies a window mode or registers a hotkey.
    native: bool,
    fullscreen: bool,
    /// A game is up and the launcher is minimised behind it.
    running: bool,
    elevated: bool,
}

impl Live {
    fn of(app: &AppWindow) -> Self {
        let native = !crate::ui_model::audio::is_headless(app);
        Self {
            native,
            fullscreen: app.window().is_fullscreen(),
            running: app.get_running(),
            elevated: native && crate::launch::is_elevated(),
        }
    }
}

/// What a Reload pushes into the running app beyond `apply_config`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reconcile {
    /// The mode to switch the window to, when it is in the other one.
    window_mode: Option<bool>,
    /// The force-stop combo to register in place of the current one.
    hotkey: Option<String>,
    zoom: u32,
    clock_12h: bool,
}

fn reconcile_plan(s: &Settings, live: Live) -> Reconcile {
    Reconcile {
        // Compared with the window, not the previous setting, and only on a
        // difference: re-applying windowed mode would undo the user's resize.
        // Not while a game is up, where it would restore the launcher over it.
        window_mode: (live.native && !live.running && live.fullscreen != s.fullscreen)
            .then_some(s.fullscreen),
        // Registered only when elevated, as at startup. Only an empty
        // combo clears the binding. A malformed edit is rejected.
        hotkey: (live.native && live.elevated).then(|| s.force_stop_hotkey.clone()),
        zoom: s.ui_zoom,
        clock_12h: s.clock_12h,
    }
}

/// A full reload or legacy migration can replace the shortcut. Preserve both
/// the working registration and its displayed status when Windows rejects it.
pub(crate) fn sync_loaded_hotkey(
    app: &AppWindow,
    loaded: &mut Settings,
    previous: &Settings,
) -> Reconcile {
    let plan = reconcile_plan(loaded, Live::of(app));
    match reload_hotkey(&plan, loaded, previous, |combo| {
        crate::hotkey::apply(app, combo)
    }) {
        Ok(()) => set_force_stop_display(app, &loaded.force_stop_hotkey),
        Err(error) => crate::hotkey::report_error(app, error),
    }
    plan
}

fn reload_hotkey(
    plan: &Reconcile,
    loaded: &mut Settings,
    previous: &Settings,
    apply: impl FnOnce(&str) -> Result<(), String>,
) -> Result<(), String> {
    if let Some(combo) = &plan.hotkey {
        apply(combo).inspect_err(|_| {
            loaded
                .force_stop_hotkey
                .clone_from(&previous.force_stop_hotkey);
        })?;
    }
    Ok(())
}

fn reconcile_runtime(app: &AppWindow, plan: Reconcile) {
    if let Some(on) = plan.window_mode {
        crate::window_mode::apply(app, on);
        crate::window_mode::defer_viewport_sync(app);
    }
    // Changes the scale only when the factor differs, so safe to repeat.
    crate::zoom::apply(app, plan.zoom);
    // The clock otherwise waits for the minute to turn over.
    app.set_clock_text(crate::clock::now_string(plan.clock_12h).into());
    // The second-screen poll owns the marquee, its monitor and the touch
    // assignment: run it now rather than at its next tick.
    app.invoke_mirror_changed();
}

/// The settings.json flag behind a Settings toggle. `None` for autostart,
/// which is a registry value rather than a setting.
fn pref_flag(s: &mut Settings, key: PrefToggle) -> Option<&mut bool> {
    Some(match key {
        PrefToggle::UpdateBefore => &mut s.update_before_launch,
        PrefToggle::IncludePre => &mut s.include_pre_releases,
        PrefToggle::Fullscreen => &mut s.fullscreen,
        PrefToggle::Attract => &mut s.attract,
        PrefToggle::AttractShuffle => &mut s.attract_shuffle,
        PrefToggle::SecondScreen => &mut s.second_screen,
        PrefToggle::SecondScreenNoTouch => &mut s.second_screen_no_touch,
        PrefToggle::TouchRouting => &mut s.touch_routing,
        PrefToggle::RelaunchCrash => &mut s.relaunch_on_crash,
        PrefToggle::LauncherUpdates => &mut s.launcher_updates,
        PrefToggle::Autostart => return None,
    })
}

/// Reflect a toggle's new value in the Settings panel.
fn show_pref(app: &AppWindow, key: PrefToggle, val: bool) {
    let prefs = app.global::<Prefs>();
    match key {
        PrefToggle::UpdateBefore => prefs.set_update_before(val),
        PrefToggle::IncludePre => prefs.set_include_pre(val),
        PrefToggle::Fullscreen => prefs.set_fullscreen(val),
        PrefToggle::Attract => prefs.set_attract(val),
        PrefToggle::AttractShuffle => prefs.set_attract_shuffle(val),
        PrefToggle::SecondScreen => prefs.set_second_screen(val),
        PrefToggle::SecondScreenNoTouch => prefs.set_second_screen_no_touch(val),
        PrefToggle::TouchRouting => prefs.set_touch_routing(val),
        PrefToggle::RelaunchCrash => prefs.set_relaunch_crash(val),
        PrefToggle::LauncherUpdates => prefs.set_launcher_updates(val),
        PrefToggle::Autostart => prefs.set_autostart(val),
    }
}

/// Switch between full-screen and windowed, from the Settings toggle or the
/// fullscreen bind alike.
fn set_fullscreen(app: &AppWindow, cfg: &Rc<RefCell<Config>>, on: bool) {
    crate::window_mode::apply(app, on);
    show_pref(app, PrefToggle::Fullscreen, on);
    crate::window_mode::defer_viewport_sync(app);
    persist_settings(Some(app), cfg, |c| c.settings.fullscreen = on);
}

use marquee_core::server::probe_server;

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [PrefToggle; 11] = [
        PrefToggle::LauncherUpdates,
        PrefToggle::UpdateBefore,
        PrefToggle::IncludePre,
        PrefToggle::Fullscreen,
        PrefToggle::Attract,
        PrefToggle::AttractShuffle,
        PrefToggle::SecondScreen,
        PrefToggle::SecondScreenNoTouch,
        PrefToggle::TouchRouting,
        PrefToggle::Autostart,
        PrefToggle::RelaunchCrash,
    ];

    #[test]
    fn each_toggle_owns_one_distinct_flag() {
        let mut s = Settings::default();
        let mut seen = Vec::new();
        for key in ALL {
            match pref_flag(&mut s, key) {
                Some(flag) => {
                    let addr = flag as *mut bool as usize;
                    assert!(!seen.contains(&addr), "{key:?} shares a flag");
                    seen.push(addr);
                }
                None => assert_eq!(key, PrefToggle::Autostart),
            }
        }
        assert_eq!(seen.len(), ALL.len() - 1);
    }

    #[test]
    fn toggles_write_the_setting_they_name() {
        let mut s = Settings {
            fullscreen: false,
            relaunch_on_crash: false,
            ..Settings::default()
        };
        *pref_flag(&mut s, PrefToggle::Fullscreen).unwrap() = true;
        *pref_flag(&mut s, PrefToggle::RelaunchCrash).unwrap() = true;
        assert!(s.fullscreen && s.relaunch_on_crash);
    }

    const IDLE: Live = Live {
        native: true,
        fullscreen: false,
        running: false,
        elevated: false,
    };

    #[test]
    fn reload_switches_window_mode_only_when_the_window_differs() {
        let windowed = Settings {
            fullscreen: false,
            ..Settings::default()
        };
        let full = Settings {
            fullscreen: true,
            ..Settings::default()
        };
        let in_fullscreen = Live {
            fullscreen: true,
            ..IDLE
        };
        assert_eq!(reconcile_plan(&full, IDLE).window_mode, Some(true));
        assert_eq!(
            reconcile_plan(&windowed, in_fullscreen).window_mode,
            Some(false)
        );
        // Already there: a resized window keeps its size and place.
        assert_eq!(reconcile_plan(&windowed, IDLE).window_mode, None);
        assert_eq!(reconcile_plan(&full, in_fullscreen).window_mode, None);
        // Never over a running game, and never without a native window.
        let running = Live {
            running: true,
            ..IDLE
        };
        let headless = Live {
            native: false,
            ..IDLE
        };
        assert_eq!(reconcile_plan(&full, running).window_mode, None);
        assert_eq!(reconcile_plan(&full, headless).window_mode, None);
    }

    #[test]
    fn reload_re_registers_the_hotkey_only_when_elevated() {
        let mut s = Settings {
            force_stop_hotkey: "Ctrl+F12".into(),
            ui_zoom: 150,
            clock_12h: true,
            ..Settings::default()
        };
        let elevated = Live {
            elevated: true,
            ..IDLE
        };
        assert_eq!(reconcile_plan(&s, IDLE).hotkey, None);
        let plan = reconcile_plan(&s, elevated);
        assert_eq!(plan.hotkey.as_deref(), Some("Ctrl+F12"));
        assert_eq!((plan.zoom, plan.clock_12h), (150, true));
        // A game running doesn't hold the hotkey back: it is what stops it.
        let running = Live {
            running: true,
            ..elevated
        };
        assert_eq!(
            reconcile_plan(&s, running).hotkey.as_deref(),
            Some("Ctrl+F12")
        );
        // Cleared in the file: passed on, so the old combo is unregistered.
        s.force_stop_hotkey.clear();
        assert_eq!(reconcile_plan(&s, elevated).hotkey.as_deref(), Some(""));
        let headless = Live {
            native: false,
            ..elevated
        };
        assert_eq!(reconcile_plan(&s, headless).hotkey, None);
    }

    #[test]
    fn rejected_hotkey_reload_keeps_only_the_previous_binding() {
        let previous = Settings {
            force_stop_hotkey: "Ctrl+F9".into(),
            ..Settings::default()
        };
        let mut loaded = Settings {
            force_stop_hotkey: "F7".into(),
            ui_zoom: 150,
            ..Settings::default()
        };
        let plan = reconcile_plan(
            &loaded,
            Live {
                elevated: true,
                ..IDLE
            },
        );
        let result = reload_hotkey(&plan, &mut loaded, &previous, |combo| {
            assert_eq!(combo, "F7");
            Err("busy".into())
        });
        assert_eq!(result, Err("busy".into()));
        assert_eq!(loaded.force_stop_hotkey, "Ctrl+F9");
        assert_eq!(loaded.ui_zoom, 150);
    }

    #[test]
    fn headless_reload_reconciles_without_a_native_window() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        crate::ui_model::audio::set_headless(&app);
        let mirrored = Rc::new(Cell::new(0));
        let count = mirrored.clone();
        app.on_mirror_changed(move || count.set(count.get() + 1));
        let s = Settings {
            fullscreen: true,
            clock_12h: true,
            force_stop_hotkey: "Ctrl+F12".into(),
            ..Settings::default()
        };
        let live = Live::of(&app);
        assert!(!live.native && !live.elevated);
        let plan = reconcile_plan(&s, live);
        assert_eq!((plan.window_mode, plan.hotkey.as_deref()), (None, None));
        // Either side of a minute turning over mid-test.
        let before = crate::clock::now_string(true);
        reconcile_runtime(&app, plan);
        let after = crate::clock::now_string(true);
        let shown = app.get_clock_text();
        assert!(shown == before.as_str() || shown == after.as_str());
        assert!(!app.window().is_fullscreen());
        assert_eq!(mirrored.get(), 1);
    }

    fn manual(changed: bool, synced: usize, errors: &[&str]) -> (ToastKind, String) {
        manual_update_toast(Ok(crate::updater::ManualUpdate {
            changed,
            synced,
            errors: errors.iter().map(|e| e.to_string()).collect(),
        }))
    }

    #[test]
    fn manual_update_toast_names_every_outcome() {
        assert_eq!(
            manual(false, 0, &[]),
            (ToastKind::Info, "spice2x is up to date".into())
        );
        assert_eq!(
            manual(true, 1, &[]),
            (
                ToastKind::Success,
                "spice2x updated · synced 1 folder".into()
            )
        );
        assert_eq!(
            manual(false, 2, &[]),
            (ToastKind::Success, "spice2x synced to 2 folders".into())
        );
        let (kind, msg) = manual(true, 2, &["a", "b"]);
        assert_eq!(kind, ToastKind::Error);
        assert!(msg.starts_with("spice2x updated") && msg.ends_with("errors: a; b"));
        let (kind, msg) = manual(false, 1, &["a"]);
        assert_eq!(kind, ToastKind::Error);
        assert!(msg.starts_with("spice2x synced to 1 folder ·"));
        assert_eq!(
            manual(false, 0, &["a"]),
            (ToastKind::Error, "spice2x sync failed: a".into())
        );
        assert_eq!(
            manual_update_toast(Err("offline".into())),
            (ToastKind::Error, "Update failed: offline".into())
        );
    }

    #[test]
    fn failed_manual_update_releases_the_card_and_a_stale_one_says_nothing() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let prefs = app.global::<Prefs>();
        let note = app.global::<Toast>();

        // What the worker reports for a panic or a thread that never started.
        let job = start_spice_update(&app, false);
        prefs.set_spice_downloading(true);
        finish_manual_update(&app, &job, Err("worker panicked".into()));
        assert!(!prefs.get_spice_updating() && !prefs.get_spice_downloading());
        assert_eq!(note.get_kind(), ToastKind::Error);
        assert_eq!(note.get_msg(), "Update failed: worker panicked");

        // Cancelled, then replaced: the old worker's late result is dropped
        // and the new job stays busy.
        let old = start_spice_update(&app, false);
        assert!(cancel_spice_update(&app));
        let current = start_spice_update(&app, false);
        finish_manual_update(&app, &old, Err("late".into()));
        assert!(prefs.get_spice_updating());
        assert_eq!(note.get_msg(), "Update failed: worker panicked");
        assert!(finish_spice_update(&app, &current));
    }
}
