// Same rule as the driver crates: every `unsafe` block says why it holds.
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

slint::include_modules!();

// Framework-independent domain logic lives in `marquee-core` and is re-exported
// here so the Slint wiring and UI model modules reference it under the same names.
pub use marquee_core::{
    appinfo, artcache, chrome, clock, config, display, display_watch, gamepad, http, launch,
    logging, monitor, palette, pin, platform, scan, segatools, shuffle, sound, spice2tux, steam,
    timing, touchroute, updater,
};

mod accent;
mod attract;
mod dead_keys;
mod hotkey;
mod keypad;
#[cfg(target_os = "linux")]
mod layer_shell;
mod state;
mod touchbridge;
mod ui_model;
mod window_mode;
mod wiring;
#[cfg(target_os = "linux")]
mod x11_focus;
mod zoom;

// Driver registration and audio-endpoint enumeration moved to
// marquee-asio-admin so the standalone tray app shares them. Re-exported under
// their old names: they are still "the launcher's modules" as far as the rest
// of this crate is concerned. Autostart goes through platform/autostart.rs,
// which hands Windows' Run key to the same crate and does XDG elsewhere.
use marquee_asio_admin::audiodev;
use marquee_asio_admin::reg as asio_reg;
use platform::autostart;

use slint::ComponentHandle;
use state::{toggle_clock_12h, SortMode, State};
use ui_model::{finish_save, toast};

/// Shared app wiring used by both the real binary (`run`) and the headless
/// end-to-end test harness (`e2e`).
fn setup_window_common(app: &AppWindow, st: &State) {
    app.global::<Theme>().set_font_ui(chrome::ui_font().into());
    app.set_app_version(option_env!("APP_VERSION").unwrap_or("dev").into());
    let about = app.global::<About>();
    about.set_version(option_env!("APP_VERSION").unwrap_or("dev").into());
    about.set_source(env!("CARGO_PKG_REPOSITORY").into());
    app.set_first_run(st.cfg.borrow().first_run);

    if config::needs_migration() {
        app.set_migration_offer(true);
    }

    app.set_games(slint::ModelRc::from(st.view.model.clone()));

    ui_model::apply_config(app, &st.view, &st.cfg.borrow(), &st.asio);
    ui_model::set_force_stop_display(app, &st.cfg.borrow().settings.force_stop_hotkey);

    {
        let app_weak = app.as_weak();
        let st = st.clone();
        app.on_migrate_legacy({
            let app_weak = app_weak.clone();
            let st = st.clone();
            move || {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                match config::migrate_and_save() {
                    Ok(mut cfg) => {
                        wiring::settings::sync_loaded_hotkey(
                            &app,
                            &mut cfg.settings,
                            &st.cfg.borrow().settings,
                        );
                        *st.cfg.borrow_mut() = cfg;
                        st.view
                            .sort_mode
                            .set(SortMode::from_str(&st.cfg.borrow().settings.sort_mode));
                        st.view.search.borrow_mut().clear();
                        app.set_search_text(Default::default());
                        ui_model::apply_config(&app, &st.view, &st.cfg.borrow(), &st.asio);
                        ui_model::warm_covers(&app, &st.view, &st.cfg);
                        app.set_migration_offer(false);
                        app.set_focused_index(0);
                        app.invoke_focus_changed();
                        toast(&app, ToastKind::Success, "Imported games.json");
                    }
                    Err(e) => {
                        toast(&app, ToastKind::Error, format!("Migration failed: {e}"));
                    }
                }
            }
        });
        app.on_dismiss_migration(move || {
            if let Some(app) = app_weak.upgrade() {
                app.set_migration_offer(false);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = st.cfg.clone();
        app.on_toggle_clock(move || {
            if let Some(app) = app_weak.upgrade() {
                let (twelve, r) = toggle_clock_12h(&cfg);
                finish_save(Some(&app), "settings", r);
                app.set_clock_text(clock::now_string(twelve).into());
            }
        });
    }

    app.set_clock_text(clock::now_string(st.cfg.borrow().settings.clock_12h).into());
    app.set_now_unix(clock::now_unix());
}

pub fn run() -> Result<(), slint::PlatformError> {
    // Named before handle_cli: the elevated child stamps the driver files with
    // whichever app extracted them, and that child is this same exe.
    asio_reg::set_app_identity(
        "Marquee Launcher",
        option_env!("APP_VERSION").unwrap_or("dev"),
    );

    // When relaunched elevated to (un)register the ASIO driver, do just that and
    // exit — before touching the log or building any UI.
    if let Some(code) = asio_reg::handle_cli() {
        std::process::exit(code);
    }

    // Before the log reset and config load: a second copy would truncate the
    // live instance's log and run its own config writer against the same files.
    let Some(instance) = platform::instance::single_instance() else {
        return Ok(());
    };

    config::reset_log();
    logging::init();

    let mut cfg = config::load();
    logging::set_level(&cfg.settings.log_level);
    // A config file that couldn't be used was set aside and replaced by
    // defaults. Said on screen once the window can show a toast; the log alone
    // left the user looking at an empty library with no reason given.
    let load_problems = std::mem::take(&mut cfg.load_problems);

    // The ASIO settings live in a file the tray app can find too. Hand them
    // over before anything reads them — State::new seeds the live volume block
    // from these values, so a stale copy here would be audible.
    let asio = if platform::HAS_ASIO {
        let a = marquee_asio_shared::SharedSettings::load();
        if config::migrate_asio_settings(&mut cfg.settings, &a) {
            config::report_save("settings", cfg.save_settings());
        }
        a
    } else {
        marquee_asio_shared::SharedSettings::inert()
    };

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let bt = std::backtrace::Backtrace::force_capture();
        log::error!(target: "panic", "{info}\n{bt}");
        default_hook(info);
    }));

    log::info!(
        "=== Marquee Launcher v{} starting — config_dir={}, log={} ===",
        option_env!("APP_VERSION").unwrap_or("dev"),
        config::config_dir().display(),
        config::log_path().display(),
    );

    #[cfg(target_os = "linux")]
    layer_shell::install_platform()?;
    let app = AppWindow::new()?;
    // Slint now has a context, but winit has not shown the window yet.
    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id("app.marqueelauncher.MarqueeLauncher")?;
    // A later launch asks this one to show itself (Unix; on Windows the later
    // launch raises the window directly).
    {
        let app_weak = app.as_weak();
        instance.set_on_raise(move || {
            let _ = app_weak.upgrade_in_event_loop(|app| {
                wiring::session::restore_main(&app);
            });
        });
    }
    dead_keys::install(app.window());

    let st = State::new(cfg, asio);
    setup_window_common(&app, &st);
    ui_model::warm_covers(&app, &st.view, &st.cfg);

    window_mode::apply(&app, st.cfg.borrow().settings.fullscreen);

    let (_asio_watch_timer, _second_screen_timers) = wiring::install_all(&app, &st);

    for problem in load_problems {
        toast(&app, ToastKind::Error, problem);
    }

    let _attract_timer = attract::install(&app, &st);

    app.invoke_focus_changed();

    let clock_timer = slint::Timer::default();
    {
        let app_weak = app.as_weak();
        let cfg = st.cfg.clone();
        // The clock shows minutes and the hero's "last played" counts in
        // minutes at best, so the UI is only touched when the minute turns
        // over: a property set every second repainted the whole window every
        // second at idle. Not at all while a game runs (the session timer is
        // wiring/session.rs's); the first tick after it ends catches up.
        let shown_minute = std::cell::Cell::new(clock::unix_secs() / 60);
        clock_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(1),
            move || {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let running = app.get_running();
                // Fine timer resolution only while someone is at the
                // launcher (timing.rs); a launch drops it at once.
                timing::set_fine(!running && launcher_is_foreground());
                if running {
                    shown_minute.set(u64::MAX);
                    return;
                }
                let minute = clock::unix_secs() / 60;
                if shown_minute.replace(minute) != minute {
                    app.set_clock_text(clock::now_string(cfg.borrow().settings.clock_12h).into());
                    app.set_now_unix(clock::now_unix());
                }
            },
        );
    }

    {
        let app_weak = app.as_weak();
        let st = st.clone();
        let combo = st.cfg.borrow().settings.force_stop_hotkey.clone();
        let elevated = launch::is_elevated();
        let ready = std::rc::Rc::new(std::cell::Cell::new(false));
        app.window()
            .set_rendering_notifier(move |state, _| {
                if matches!(state, slint::RenderingState::BeforeRendering) {
                    if let Some(app) = app_weak.upgrade() {
                        // Slint pre-renders X11 windows before the first winit redraw.
                        #[cfg(target_os = "linux")]
                        window_mode::linux::ensure_primary_fullscreen();
                        zoom::keep(&app);
                        window_mode::sync_viewport(&app);
                        wiring::hero::viewport_check(&app);
                    }
                }
                if ready.get() {
                    return;
                }
                if !matches!(state, slint::RenderingState::AfterRendering) {
                    return;
                }
                ready.set(true);
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                if elevated {
                    if let Err(error) = hotkey::apply(&app, &combo) {
                        // Keep the saved combo for a retry on Reload. The row
                        // must still offer Clear while the shortcut is inactive.
                        app.global::<Controls>()
                            .set_force_stop_hotkey("Unavailable".into());
                        hotkey::report_error(&app, error);
                    }
                }
                wiring::hero::prewarm(&app, &st);
            })
            .map_err(|e| slint::PlatformError::Other(format!("rendering notifier: {e}")))?;
    }

    // Recorded here, applied by the rendering notifier once the native window
    // exists: the zoom is computed from the window's monitor.
    zoom::apply(&app, st.cfg.borrow().settings.ui_zoom);
    let result = if window_mode::is_wayland() {
        // Restoring the launcher briefly hides the last window when there is
        // no marquee. Only the explicit quit handler should stop the loop.
        app.show()?;
        let result = slint::run_event_loop_until_quit();
        let _ = app.hide();
        result
    } else {
        app.run()
    };
    wiring::launch::shutdown(&st);
    touchroute::restore();
    for error in wiring::exit::flush(&st.asio) {
        log::error!("Final save on exit: {error}");
    }
    result
}

/// End-to-end headless testing harness for driving the real Slint `AppWindow`,
/// all wired callbacks, panel navigation, controller input, art caching, and
/// config persistence against an isolated temporary directory.
pub mod e2e {
    use super::*;
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;

    pub struct TestApp {
        pub app: AppWindow,
        pub cfg: Rc<RefCell<config::Config>>,
        pub config_dir: PathBuf,
        st: State,
        _asio_watch: slint::Timer,
        _attract_timer: Rc<slint::Timer>,
    }

    impl TestApp {
        /// Mount a fully-wired headless `AppWindow` backed by `config_dir`.
        /// Caller must have initialized a Slint testing backend first
        /// (e.g. `i_slint_backend_testing::init_no_event_loop()`).
        pub fn mount(config_dir: PathBuf) -> Result<Self, slint::PlatformError> {
            let _ = std::fs::create_dir_all(&config_dir);
            config::set_config_dir_override(Some(config_dir.clone()));

            let mut cfg = config::load();
            let load_problems = std::mem::take(&mut cfg.load_problems);
            let asio = marquee_asio_shared::SharedSettings::inert();

            let app = AppWindow::new()?;
            ui_model::audio::set_headless(&app);
            // Never open the live driver mapping in headless mode.
            let st = State::with_volume(cfg, asio, None);
            setup_window_common(&app, &st);
            // Lift the startup splash immediately in headless E2E mode (tests
            // that want to exercise background cover warming can set `warming`
            // explicitly).
            app.set_warming(false);

            let asio_watch = wiring::install_headless(&app, &st);
            for problem in load_problems {
                toast(&app, ToastKind::Error, problem);
            }
            let attract_timer = attract::install(&app, &st);
            app.invoke_focus_changed();

            Ok(Self {
                app,
                cfg: st.cfg.clone(),
                config_dir,
                st,
                _asio_watch: asio_watch,
                _attract_timer: attract_timer,
            })
        }

        /// Attach a real wired `MarqueeWindow` synced to `self.app` via the
        /// same `mirror-changed` + `create_marquee_window` path used on a
        /// multi-monitor setup.
        pub fn attach_marquee(&self) -> MarqueeWindow {
            let app_weak = self.app.as_weak();
            let win = wiring::second_screen::create_marquee_window(&app_weak, &self.st)
                .expect("create wired MarqueeWindow");
            win.set_show_volume(self.app.global::<Audio>().get_registered());
            let win_weak = win.as_weak();
            let st = self.st.clone();
            self.app.on_mirror_changed(move || {
                if let (Some(app), Some(w)) = (app_weak.upgrade(), win_weak.upgrade()) {
                    wiring::second_screen::sync_session(&app, &w, &st);
                    w.set_show_volume(app.global::<Audio>().get_registered());
                }
            });
            win
        }

        /// Dispatch a controller or keyboard `gamepad::Action` through the
        /// live `wiring::controls` pipeline.
        pub fn send_action(&self, action: gamepad::Action, origin: &gamepad::Origin) {
            wiring::controls::dispatch_action(&self.app, action, origin);
        }

        /// Dispatch a keyboard action (vertical navigation enabled).
        pub fn send_key_action(&self, action: gamepad::Action) {
            let origin = gamepad::Origin::keyboard(true);
            self.send_action(action, &origin);
        }

        /// Dispatch a gamepad action (either 4-way or 2-button horizontal pad).
        pub fn send_pad_action(&self, action: gamepad::Action, vertical: bool) {
            let origin = gamepad::Origin {
                pad: Some(std::sync::Arc::from("test-pad")),
                vertical,
            };
            self.send_action(action, &origin);
        }

        /// Simulate a device arrival without accessing physical controllers.
        pub fn connect_pad(&self, id: &str, name: &str) {
            self.st
                .gp_shared
                .lock()
                .unwrap()
                .connected
                .push((id.into(), name.into()));
            self.app
                .global::<QuickBind>()
                .invoke_check(id.into(), name.into());
        }

        /// Flush all coalesced background config saves to `self.config_dir`.
        pub fn flush_saves(&self) {
            config::flush_saves();
        }

        /// Path inside this test's isolated config directory.
        pub fn path(&self, name: &str) -> PathBuf {
            self.config_dir.join(name)
        }
    }

    impl Drop for TestApp {
        fn drop(&mut self) {
            config::flush_saves();
            config::set_config_dir_override(None);
        }
    }

    /// Helper to create a unique scratch directory for an E2E test.
    pub fn scratch_dir(name: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("marquee-e2e-{}-{}-{name}", std::process::id(), n));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    /// Remove a scratch directory created by `scratch_dir`.
    pub fn cleanup_dir(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(windows)]
pub(crate) fn launcher_is_foreground() -> bool {
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    // SAFETY: Plain-value calls; pid is a local the call writes.
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        pid != 0 && pid == GetCurrentProcessId()
    }
}

/// Whether the main window has the focus, as winit last reported it.
#[cfg(not(windows))]
pub(crate) fn launcher_is_foreground() -> bool {
    dead_keys::window_focused()
}
