use super::persist::persist_settings;
use crate::config::{self, is_dark_theme, Config, Settings, THEME_DARK, THEME_LIGHT};
use crate::state::{SortMode, State};
use crate::ui_model::*;
use crate::{
    gamepad, updater, AppWindow, Nav, PrefToggle, Prefs, Servers, Theme, Toast, ToastKind,
};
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
            *cfg.borrow_mut() = config::load();
            // Reload means "re-read everything from disk", so take the ASIO
            // file too rather than waiting for the watch timer to notice, and
            // push the levels it holds to any running driver.
            asio.reload();
            crate::state::publish_volume(&asio, &volume);
            if let Some(app) = app_weak.upgrade() {
                view.sort_mode
                    .set(SortMode::from_str(&cfg.borrow().settings.sort_mode));
                view.search.borrow_mut().clear();
                app.set_search_text(Default::default());
                apply_config(&app, &view, &cfg.borrow(), &asio);
                crate::ui_model::warm_covers(&app, &view, &cfg);
                crate::wiring::hero::invalidate_and_refresh(&app);
                let mut s = gp_shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.profiles = gamepad::parse_profiles(&cfg.borrow().settings.bindings.controllers);
                s.reprime = true;
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Prefs>().on_update_spice(move || {
            let Some(app) = app_weak.upgrade() else { return };
            if app.global::<Prefs>().get_spice_updating() {
                return;
            }
            app.global::<Prefs>().set_spice_updating(true);
            app.global::<Prefs>().set_spice_downloading(false);
            app.global::<Prefs>().set_spice_progress(0.0);
            let include_pre = cfg.borrow().settings.include_pre_releases;
            let games = cfg.borrow().library.games.clone();
            let aw = app.as_weak();
            std::thread::spawn(move || {
                let progress = progress_reporter(aw.clone());
                let result = updater::update_spice(include_pre, config::append_log, progress);
                let (synced, sync_errors) = updater::sync_all_spice(&games);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(app) = aw.upgrade() else { return };
                    app.global::<Prefs>().set_spice_updating(false);
                    app.global::<Prefs>().set_spice_downloading(false);
                    app.global::<Prefs>().set_spice_progress(0.0);
                    app.global::<Prefs>()
                        .set_spice_version(config::cache_version().unwrap_or_default().into());
                    match result {
                        Ok(changed) => {
                            let folders = if synced == 1 { "folder" } else { "folders" };
                            let (kind, msg) = if !sync_errors.is_empty() {
                                let detail = sync_errors.join("; ");
                                let msg = if changed {
                                    format!("spice2x updated · synced {synced} {folders} · errors: {detail}")
                                } else if synced > 0 {
                                    format!("spice2x synced to {synced} {folders} · errors: {detail}")
                                } else {
                                    format!("spice2x sync failed: {detail}")
                                };
                                (ToastKind::Error, msg)
                            } else if changed {
                                (ToastKind::Success, format!("spice2x updated · synced {synced} {folders}"))
                            } else if synced > 0 {
                                (ToastKind::Success, format!("spice2x synced to {synced} {folders}"))
                            } else {
                                (ToastKind::Info, "spice2x is up to date".to_string())
                            };
                            toast(&app, kind, msg);
                        }
                        Err(e) => toast(&app, ToastKind::Error, format!("Update failed: {e}")),
                    }
                });
            });
        });
    }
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

    const ALL: [PrefToggle; 10] = [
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
}
