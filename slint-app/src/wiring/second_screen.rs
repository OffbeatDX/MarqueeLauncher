use super::games::toggle_favorite_at;
use super::launch::start_game;
use super::persist::persist_settings_weak;
use crate::config::is_dark_theme;
use crate::config::{self, Config};
use crate::state::State;
use crate::ui_model::*;
use crate::{monitor, touchbridge, AppWindow, Audio, MarqueeWindow, Prefs, Theme};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

pub(crate) fn install(app: &AppWindow, st: &State) -> (slint::Timer, Rc<slint::Timer>) {
    let State {
        cfg,
        pid_state,
        view,
        can_stop,
        volume,
        asio,
        ..
    } = st;

    let second_win: Rc<RefCell<Option<MarqueeWindow>>> = Rc::new(RefCell::new(None));
    let last_mon: Rc<RefCell<Option<monitor::MonInfo>>> = Rc::new(RefCell::new(None));
    let shown: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let last_sig: Rc<RefCell<String>> = Rc::new(RefCell::new(String::new()));
    let touch_bridge = touchbridge::Bridge::create();
    {
        let tb = touch_bridge.clone();
        crate::touchroute::set_on_switch_away(Some(std::sync::Arc::new(move || {
            tb.release_contacts();
        })));
    }

    // A fast tick that only runs while covers are still streaming in: it
    // repaints the marquee so covers patched after the splash lifted show up
    // there too, and stops itself once the last one is in. Everything else the
    // marquee mirrors (running, can-stop, theme, clock) is pushed by the slow
    // poll below, which also runs whenever one of them changes.
    let redraw_timer = Rc::new(slint::Timer::default());
    let kick_redraw: Rc<dyn Fn()> = {
        let app_weak = app.as_weak();
        let win = second_win.clone();
        let shown = shown.clone();
        let timer = Rc::downgrade(&redraw_timer);
        Rc::new(move || {
            let (Some(app), Some(t)) = (app_weak.upgrade(), timer.upgrade()) else {
                return;
            };
            if t.running() || !shown.get() || !streaming(&app) {
                return;
            }
            let app_weak = app_weak.clone();
            let win = win.clone();
            let shown = shown.clone();
            let timer = timer.clone();
            t.start(
                slint::TimerMode::Repeated,
                std::time::Duration::from_millis(16),
                move || {
                    let app = app_weak.upgrade();
                    let done = match (&app, win.borrow().as_ref()) {
                        (Some(app), Some(w)) if shown.get() => {
                            w.set_warming(app.get_warming());
                            w.window().request_redraw();
                            !streaming(app)
                        }
                        _ => true,
                    };
                    if done {
                        if let Some(t) = timer.upgrade() {
                            t.stop();
                        }
                    }
                },
            );
        })
    };
    {
        let kick = kick_redraw.clone();
        crate::ui_model::on_warm_start(move || kick());
    }

    let poll_timer = slint::Timer::default();
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let _pid_state = pid_state.clone();
        let view = view.clone();
        let _can_stop = can_stop.clone();
        let _volume = volume.clone();
        let asio = asio.clone();
        let st = st.clone();
        let touch_bridge = touch_bridge.clone();
        let kick_redraw = kick_redraw.clone();
        let last_dark: Cell<Option<bool>> = Cell::new(None);
        let installed = Cell::new(false);
        let grid_installed = Cell::new(false);
        let last_running = Cell::new(false);
        // Enumerating monitors/pointer devices every tick is polling for events Windows
        // already delivers. The watcher flags WM_DISPLAYCHANGE/WM_DEVICECHANGE/
        // WM_POINTERDEVICECHANGE; between events the last snapshot is reused. A slow
        // fallback re-enumeration covers a missed broadcast (and non-Windows builds).
        let watch = crate::display_watch::start();
        let snap_cache: RefCell<Option<monitor::Snapshot>> = RefCell::new(None);
        let last_enum = Cell::new(std::time::Instant::now());
        const REENUM_FALLBACK: std::time::Duration = std::time::Duration::from_secs(30);
        let tick: Rc<dyn Fn()> = Rc::new(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let hide = |win: &RefCell<Option<MarqueeWindow>>| {
                if shown.get() {
                    if let Some(w) = win.borrow().as_ref() {
                        let _ = w.hide();
                    }
                    shown.set(false);
                }
                *last_mon.borrow_mut() = None;
                touch_bridge.update(false, None, None, None, false);
            };

            if !cfg.borrow().settings.second_screen {
                hide(&second_win);
                // Nothing to keep touch on: put back what the launcher moved.
                crate::touchroute::sync(false, None, None, false);
                return;
            }

            let ov = {
                let n = cfg.borrow().settings.second_screen_monitor;
                if n < 0 {
                    None
                } else {
                    Some(n as usize)
                }
            };
            let no_touch = cfg.borrow().settings.second_screen_no_touch;
            let manage_touch = cfg.borrow().settings.touch_routing;
            let stale = watch.take_dirty()
                || last_enum.get().elapsed() >= REENUM_FALLBACK
                || snap_cache.borrow().is_none();
            if stale {
                *snap_cache.borrow_mut() = Some(monitor::snapshot());
                last_enum.set(std::time::Instant::now());
            }
            // Decided every tick (it's pure), so a settings change applies at
            // once without enumerating again. While the launcher manages
            // touch, the marquee's monitor is held: where touch is mapped is
            // then partly the launcher's own doing (see monitor::decide).
            {
                let mut cache = snap_cache.borrow_mut();
                let Some(snap) = cache.as_mut() else {
                    return;
                };
                snap.decide(ov, no_touch, crate::touchroute::hold());
            }
            let cache = snap_cache.borrow();
            let Some(snap) = cache.as_ref() else {
                return;
            };
            let sig = snap.signature();
            if *last_sig.borrow() != sig {
                log::info!(target: "monitor", "{}", snap.report());
                *last_sig.borrow_mut() = sig;
                let opts: Vec<slint::SharedString> =
                    snap.monitor_options().into_iter().map(Into::into).collect();
                app.global::<Prefs>()
                    .set_monitor_options(slint::ModelRc::from(Rc::new(VecModel::from(opts))));
                let sel = cfg.borrow().settings.second_screen_monitor;
                app.global::<Prefs>()
                    .set_monitor_index(if sel < 0 { 0 } else { sel + 1 });
            }

            let primary = snap.monitors.iter().find(|x| x.primary).cloned();
            // Keep touch where it belongs; on a fresh enumeration (a display
            // change, or the touchscreen replugged, which reverts it to
            // Windows' choice) re-assert it. The switches at a game's start and
            // end happen at once in do_launch and session::end, not here.
            crate::touchroute::sync(
                manage_touch,
                snap.chosen.as_ref().map(|m| m.hmonitor),
                primary.as_ref().map(|m| m.hmonitor),
                stale,
            );
            match snap.chosen.clone() {
                Some(m) => {
                    if second_win.borrow().is_none() {
                        *second_win.borrow_mut() = create_marquee_window(&app_weak, &st);
                        last_dark.set(None);
                    }
                    if let Some(w) = second_win.borrow().as_ref() {
                        let pos = slint::PhysicalPosition::new(m.left, m.top);
                        let size =
                            slint::PhysicalSize::new(m.width.max(1) as u32, m.height.max(1) as u32);
                        // Don't trust that a previously applied rect stuck: on mixed-DPI
                        // setups Windows re-applies a "suggested rect" when a window
                        // crosses monitors, and show() can adjust geometry — either
                        // leaves the marquee bleeding onto a neighbouring monitor.
                        // Re-pin whenever the actual geometry drifts from the target.
                        let placed = last_mon.borrow().as_ref() == Some(&m);
                        let drifted = placed
                            && shown.get()
                            && (w.window().position() != pos || w.window().size() != size);
                        if !placed || drifted {
                            if drifted {
                                log::info!(
                                    target: "monitor",
                                    "subscreen window drifted to {:?} {:?}; re-pinning to monitor rect",
                                    w.window().position(),
                                    w.window().size()
                                );
                            }
                            w.window().set_position(pos);
                            w.window().set_size(size);
                            *last_mon.borrow_mut() = Some(m.clone());
                        }
                        let running_now = app.get_running();
                        if running_now && !last_running.get() {
                            if let Some(idx) = focused_game_index(&app, &view) {
                                let c = cfg.borrow();
                                if let Some(ge) = c.library.games.get(idx) {
                                    show_now_game(w, &c, ge);
                                }
                            }
                        }
                        last_running.set(running_now);
                        w.set_running(running_now);
                        w.set_elapsed(if running_now {
                            super::session::elapsed_secs_now()
                        } else {
                            0
                        });
                        w.set_can_stop(app.get_can_stop());
                        w.set_warming(app.get_warming());
                        sync_search(&app, w);
                        // Setting an unchanged value is a no-op in Slint, so
                        // the minute-resolution clock only repaints when it
                        // turns over. The theme is marked on change.
                        w.set_clock_text(
                            crate::clock::now_string(cfg.borrow().settings.clock_12h).into(),
                        );
                        let dark = is_dark_theme(&cfg.borrow().settings.theme);
                        if last_dark.get() != Some(dark) {
                            w.global::<Theme>().set_dark(dark);
                            last_dark.set(Some(dark));
                        }
                        // Mirror the app's registration flag rather than
                        // re-querying the registry every tick, so the rail
                        // appears as soon as the driver is registered.
                        w.set_show_volume(app.global::<Audio>().get_registered());
                        // Re-read the levels each tick so the marquee follows
                        // the Settings sliders — and the tray app's faders,
                        // which land in the same AsioSettings.
                        {
                            let a = asio.get();
                            w.set_output_volume(a.output_volume as i32);
                            w.set_loopback_volume(a.loopback_volume as i32);
                            w.set_loopback_enabled(
                                a.mirror_enabled && !a.mirror_device_id.is_empty(),
                            );
                            // Committed tile scale; a pinch multiplies it live
                            // in the UI and commits back through the callback.
                            w.set_tile_scale(cfg.borrow().settings.marquee_tile_scale);
                        }
                        if !shown.get() {
                            let _ = w.show();
                            shown.set(true);
                            // Mapping the window can move/resize it (DPI reconciliation,
                            // preferred-size application) — assert the rect again now
                            // rather than waiting for the next tick to catch the drift.
                            w.window().set_position(pos);
                            w.window().set_size(size);
                        }
                        if !installed.get() && touchbridge::install_main(&touch_bridge) {
                            installed.set(true);
                            log::info!(target: "touchbridge", "subclassed main window");
                        }
                        if !grid_installed.get() && touchbridge::install_grid(&touch_bridge) {
                            grid_installed.set(true);
                            log::info!(target: "touchbridge", "subclassed grid window");
                        }
                        touch_bridge.update(true, primary, Some(m), Some(w.as_weak()), running_now);
                    }
                    kick_redraw();
                }
                None => hide(&second_win),
            }
        });
        {
            let tick = tick.clone();
            poll_timer.start(
                slint::TimerMode::Repeated,
                std::time::Duration::from_millis(1500),
                move || tick(),
            );
        }
        {
            // Running, can-stop and the theme reach the marquee as they change.
            let tick = tick.clone();
            app.on_mirror_changed(move || tick());
        }
        slint::Timer::single_shot(std::time::Duration::ZERO, move || tick());
    }

    (poll_timer, redraw_timer)
}

/// Covers are still arriving: the splash is up or a warm run is patching.
fn streaming(app: &AppWindow) -> bool {
    app.get_warming() || crate::ui_model::covers_streaming()
}

fn show_now_game(w: &MarqueeWindow, c: &Config, ge: &config::GameEntry) {
    // Show the tile immediately without art, then decode the banner (up to 1600px) on a
    // worker and patch it in. Decoding on the event loop here stalls the frame at the exact
    // moment a game launches.
    w.set_now_game(to_ui_game_no_art(c, ge));
    let source = banner_path(ge).to_string();
    if source.trim().is_empty() {
        return;
    }
    let want = ge.name.clone();
    let ww = w.as_weak();
    std::thread::spawn(move || {
        let Some(art) = crate::artcache::ensure(&source, BANNER_MAX_EDGE) else {
            return;
        };
        let px = cached_to_pixels(art);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = ww.upgrade() else { return };
            let mut g = w.get_now_game();
            if g.name.as_str() != want {
                return; // a different game started while we were decoding
            }
            g.banner = slint::Image::from_rgba8(px);
            g.has_banner = true;
            w.set_now_game(g);
        });
    });
}

/// Mirror the main window's search query and typing focus onto the subscreen.
/// Focusing the main search box opens search (and the OSD keyboard) on the
/// subscreen; leaving it or starting a game puts them away again.
pub(crate) fn sync_search(app: &AppWindow, w: &MarqueeWindow) {
    let text = app.get_search_text();
    if w.get_search_text() != text {
        w.set_search_text(text);
    }
    let want_open = !app.get_running() && app.get_search_focused();
    if w.get_search_open() != want_open {
        w.set_search_open(want_open);
    }
}

/// Feed one on-screen keyboard key into the launcher search. Letters, space,
/// '-' and '.' extend the query; Backspace trims it; Enter launches the top
/// result and closes search. The query drives the shared View through the app's
/// search-text, so the main window filters in step.
fn apply_search_key(w: &MarqueeWindow, app_weak: &slint::Weak<AppWindow>, vk: i32) {
    let current = || {
        app_weak
            .upgrade()
            .map(|a| a.get_search_text().to_string())
            .unwrap_or_else(|| w.get_search_text().to_string())
    };
    match vk {
        8 => {
            let mut q = current();
            q.pop();
            set_search_query(w, app_weak, &q);
        }
        13 => {
            if w.get_games().row_count() == 0 {
                return;
            }
            if let Some(app) = app_weak.upgrade() {
                app.invoke_unfocus_search();
            }
            w.set_search_open(false);
            w.set_search_text(Default::default());
            // Launch the top result; the tile handler clears the shared search.
            w.invoke_tile_launched(0);
        }
        _ => {
            if let Some(c) = search_char(vk) {
                let mut q = current();
                q.push(c);
                set_search_query(w, app_weak, &q);
            }
        }
    }
}

fn set_search_query(w: &MarqueeWindow, app_weak: &slint::Weak<AppWindow>, q: &str) {
    w.set_search_text(q.into());
    if let Some(app) = app_weak.upgrade() {
        // Drives the shared View rebuild via the app's search-changed handler.
        app.set_search_text(q.into());
    }
}

/// The subset of the on-screen keyboard that makes sense in a search box.
fn search_char(vk: i32) -> Option<char> {
    match vk {
        0x41..=0x5A => Some((b'a' + (vk as u8 - 0x41)) as char), // A–Z → lowercase
        0x20 => Some(' '),
        0xBD => Some('-'),
        0xBE => Some('.'),
        _ => None,
    }
}

/// Seed the marquee's volume rail and wire its two sliders. The rail only
/// appears once the driver is registered — without it there is nothing in the
/// game process to receive the levels.
///
/// `AsioSettings` is the single source of truth for the levels: this pushes
/// changes straight into the Settings panel's copy, and the periodic tick
/// re-reads them into the marquee, so moving either slider moves the other —
/// and so does moving the tray app's fader.
fn wire_volume(
    win: &MarqueeWindow,
    app_weak: &slint::Weak<AppWindow>,
    asio: &Rc<marquee_asio_shared::SharedSettings>,
    volume: &Rc<Option<marquee_asio_shared::VolumeShare>>,
) {
    {
        let a = asio.get();
        win.set_output_volume(a.output_volume as i32);
        win.set_loopback_volume(a.loopback_volume as i32);
        win.set_loopback_enabled(a.mirror_enabled && !a.mirror_device_id.is_empty());
    }
    for output in [true, false] {
        let asio = asio.clone();
        let volume = volume.clone();
        let aw = app_weak.clone();
        let handler = move |v: i32| {
            let v = crate::state::set_volume(&asio, &volume, output, v);
            if let Some(app) = aw.upgrade() {
                if output {
                    app.global::<Audio>().set_output_volume(v);
                } else {
                    app.global::<Audio>().set_loopback_volume(v);
                }
            }
        };
        if output {
            win.on_output_volume_changed(handler);
        } else {
            win.on_loopback_volume_changed(handler);
        }
    }
}

pub(crate) fn create_marquee_window(
    app_weak: &slint::Weak<AppWindow>,
    st: &State,
) -> Option<MarqueeWindow> {
    let State {
        cfg,
        pid_state,
        view,
        can_stop,
        volume,
        asio,
        ..
    } = st;
    let win = MarqueeWindow::new().ok()?;
    win.global::<Theme>()
        .set_font_ui(crate::chrome::ui_font().into());
    win.set_games(ModelRc::from(view.model.clone()));
    if let Some(app) = app_weak.upgrade() {
        win.set_warming(app.get_warming());
        sync_search(&app, &win);
    }
    win.set_clock_text(crate::clock::now_string(cfg.borrow().settings.clock_12h).into());
    win.set_can_stop(can_stop.load(std::sync::atomic::Ordering::Relaxed));
    win.set_tile_scale(cfg.borrow().settings.marquee_tile_scale);
    wire_volume(&win, app_weak, asio, volume);

    // A pinch on the grid reports its factor when the fingers lift; fold it into
    // the committed scale (clamped) and persist. The tick pushes it back, but set
    // it here too so the grid holds the new size without a frame of the old one.
    {
        let app_weak = app_weak.clone();
        let cfg = cfg.clone();
        let win_weak = win.as_weak();
        win.on_tile_scale_pinched(move |factor| {
            let next = (cfg.borrow().settings.marquee_tile_scale * factor).clamp(
                config::MARQUEE_TILE_SCALE_MIN,
                config::MARQUEE_TILE_SCALE_MAX,
            );
            persist_settings_weak(&app_weak, &cfg, |c| c.settings.marquee_tile_scale = next);
            if let Some(w) = win_weak.upgrade() {
                w.set_tile_scale(next);
            }
        });
    }

    {
        let win_weak = win.as_weak();
        crate::accent::register(move |a, b| {
            let Some(w) = win_weak.upgrade() else {
                return false;
            };
            let t = w.global::<Theme>();
            t.set_accent_a(a);
            t.set_accent_b(b);
            w.window().request_redraw();
            true
        });
    }

    win.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });

    {
        let aw = app_weak.clone();
        let win_weak = win.as_weak();
        win.on_stop(move || {
            if let Some(app) = aw.upgrade() {
                app.invoke_stop();
            }
            if let Some(w) = win_weak.upgrade() {
                w.set_running(false);
            }
        });
    }

    wire_keypad(&win, app_weak, cfg, Side::Right);
    wire_keypad(&win, app_weak, cfg, Side::Left);
    // With search open and no game running, the on-screen keyboard filters the
    // launcher instead of typing into the foreground. Otherwise it is forwarded
    // as before: the marquee is WS_EX_NOACTIVATE (touchbridge.rs), so tapping it
    // never takes focus and the synthetic keys land in the running game.
    {
        let aw = app_weak.clone();
        let win_weak = win.as_weak();
        win.on_kbd_key(move |vk, ctrl, alt, shift| {
            let searching = win_weak
                .upgrade()
                .map(|w| !w.get_running() && w.get_search_open())
                .unwrap_or(false);
            if searching {
                if let Some(w) = win_weak.upgrade() {
                    apply_search_key(&w, &aw, vk);
                }
                return;
            }
            if vk != 0 {
                crate::keypad::tap_with_mods(vk as u32, ctrl, alt, shift);
            }
        });
    }
    // Toggling search on the subscreen keeps the main window's search box in
    // step: opening focuses it (preserving any active query), closing clears
    // the query and hands focus back to the library.
    {
        let aw = app_weak.clone();
        let win_weak = win.as_weak();
        win.on_search_toggled(move |open| {
            if open {
                let Some(app) = aw.upgrade() else { return };
                if app.get_running() {
                    if let Some(w) = win_weak.upgrade() {
                        w.set_search_open(false);
                    }
                    return;
                }
                if let Some(w) = win_weak.upgrade() {
                    w.set_search_text(app.get_search_text());
                }
                app.invoke_focus_search();
            } else {
                if let Some(app) = aw.upgrade() {
                    app.set_search_text(Default::default());
                    app.invoke_unfocus_search();
                }
                if let Some(w) = win_weak.upgrade() {
                    w.set_search_text(Default::default());
                }
            }
        });
    }
    // Dismissing the OSD keyboard via its own toggle exits search focus on both
    // windows without wiping the active filter, so the filtered tiles underneath
    // stay tappable.
    {
        let aw = app_weak.clone();
        win.on_search_kbd_closed(move || {
            if let Some(app) = aw.upgrade() {
                app.invoke_unfocus_search();
            }
        });
    }
    {
        let c = cfg.borrow();
        let (rp, rr, lp, lr) = (
            c.settings.keypad_right_phone,
            c.settings.keypad_right_random,
            c.settings.keypad_left_phone,
            c.settings.keypad_left_random,
        );
        drop(c);
        win.set_right_phone(rp);
        win.set_right_random(rr);
        win.set_left_phone(lp);
        win.set_left_random(lr);
        set_digits(&win, Side::Right, digit_order(rp, rr));
        set_digits(&win, Side::Left, digit_order(lp, lr));
    }

    {
        let aw = app_weak.clone();
        let cfg = cfg.clone();
        let win_weak = win.as_weak();
        win.on_toggle_clock(move || {
            let (twelve, r) = crate::state::toggle_clock_12h(&cfg);
            if let Some(app) = aw.upgrade() {
                finish_save(Some(&app), "settings", r);
                app.set_clock_text(crate::clock::now_string(twelve).into());
            } else {
                config::report_save("settings", r);
            }
            if let Some(w) = win_weak.upgrade() {
                w.set_clock_text(crate::clock::now_string(twelve).into());
            }
        });
    }

    {
        let aw = app_weak.clone();
        let _pid_state = pid_state.clone();
        let view = view.clone();
        let st = st.clone();
        let win_weak = win.as_weak();
        win.on_tile_launched(move |idx| {
            let Some(app) = aw.upgrade() else { return };
            if app.get_running() {
                return;
            }
            let Some(config_idx) = view.source_index(idx) else {
                return;
            };
            clear_search(&app, &view);
            app.invoke_unfocus_search();
            if let Some(pos) = view.display_of(config_idx) {
                app.set_focused_index(pos);
            }
            start_game(&app, &aw, &st, false);
            if let Some(w) = win_weak.upgrade() {
                // Leave search: the shared query was just cleared above.
                // `show_now_game` runs from the `running` transition (`tick`)
                // so a failed launch or pre-launch update never flashes the live card.
                w.set_search_open(false);
                w.set_search_text(Default::default());
                w.set_running(app.get_running());
            }
        });
    }

    // Long-pressing a tile toggles its favorite. Shares the main window's
    // favorite path (they share the View), so the heart shows on both surfaces.
    {
        let aw = app_weak.clone();
        let cfg = cfg.clone();
        let view = view.clone();
        win.on_tile_favorited(move |idx| {
            let Some(config_idx) = view.source_index(idx) else {
                return;
            };
            let app = aw.upgrade();
            toggle_favorite_at(app.as_ref(), &cfg, &view, config_idx);
        });
    }
    Some(win)
}

#[derive(Clone, Copy)]
enum Side {
    Right,
    Left,
}

fn vk_for_numpad(code: i32) -> u32 {
    match code {
        0..=9 => 0x60 + code as u32,
        10 => 0x08,
        11 => 0x0D,
        _ => 0,
    }
}

fn vk_for_toprow(code: i32) -> u32 {
    match code {
        0..=9 => 0x30 + code as u32,
        10 => 0x08,
        11 => 0x0D,
        _ => 0,
    }
}

fn vk_for_side(side: Side, code: i32) -> u32 {
    match side {
        Side::Right => vk_for_numpad(code),
        Side::Left => vk_for_toprow(code),
    }
}

fn digit_order(phone: bool, random: bool) -> Vec<i32> {
    if random {
        return shuffle_digits();
    }
    if phone {
        vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 0]
    } else {
        vec![7, 8, 9, 4, 5, 6, 1, 2, 3, 0]
    }
}

fn shuffle_digits() -> Vec<i32> {
    let mut v: Vec<i32> = (0..10).collect();
    crate::shuffle::shuffle(&mut v, crate::shuffle::time_seed());
    v
}

fn set_digits(win: &MarqueeWindow, side: Side, v: Vec<i32>) {
    let m: ModelRc<i32> = Rc::new(VecModel::from(v)).into();
    match side {
        Side::Right => win.set_right_digits(m),
        Side::Left => win.set_left_digits(m),
    }
}

fn cfg_phone(c: &Config, side: Side) -> bool {
    match side {
        Side::Right => c.settings.keypad_right_phone,
        Side::Left => c.settings.keypad_left_phone,
    }
}

fn cfg_random(c: &Config, side: Side) -> bool {
    match side {
        Side::Right => c.settings.keypad_right_random,
        Side::Left => c.settings.keypad_left_random,
    }
}

fn wire_keypad(
    win: &MarqueeWindow,
    app_weak: &slint::Weak<AppWindow>,
    cfg: &Rc<RefCell<Config>>,
    side: Side,
) {
    {
        let ww = win.as_weak();
        let key_cb = move |code: i32| {
            let running = ww.upgrade().map(|w| w.get_running()).unwrap_or(false);
            // When no game is focused (launcher / PIN pad / search), numpad
            // digits must be NumLock-independent, so send the top-row VK — the
            // right keypad's numpad VKs otherwise arrive as End/Arrows/etc when
            // NumLock is off (and numpad-5 yields no event at all). While a game
            // runs, keep the numpad VK the game expects.
            let vk = if !running && (0..=9).contains(&code) {
                0x30 + code as u32
            } else {
                vk_for_side(side, code)
            };
            if vk != 0 {
                crate::keypad::tap(vk);
            }
        };
        match side {
            Side::Right => win.on_right_key(key_cb),
            Side::Left => win.on_left_key(key_cb),
        }
    }

    {
        let cfg = cfg.clone();
        let app_weak = app_weak.clone();
        let ww = win.as_weak();
        let cb = move || {
            let phone = !cfg_phone(&cfg.borrow(), side);
            persist_settings_weak(&app_weak, &cfg, |c| match side {
                Side::Right => c.settings.keypad_right_phone = phone,
                Side::Left => c.settings.keypad_left_phone = phone,
            });
            let random = cfg_random(&cfg.borrow(), side);
            if let Some(w) = ww.upgrade() {
                match side {
                    Side::Right => w.set_right_phone(phone),
                    Side::Left => w.set_left_phone(phone),
                }
                if !random {
                    set_digits(&w, side, digit_order(phone, false));
                }
            }
        };
        match side {
            Side::Right => win.on_right_toggle_order(cb),
            Side::Left => win.on_left_toggle_order(cb),
        }
    }

    {
        let cfg = cfg.clone();
        let app_weak = app_weak.clone();
        let ww = win.as_weak();
        let cb = move || {
            let random = !cfg_random(&cfg.borrow(), side);
            persist_settings_weak(&app_weak, &cfg, |c| match side {
                Side::Right => c.settings.keypad_right_random = random,
                Side::Left => c.settings.keypad_left_random = random,
            });
            let phone = cfg_phone(&cfg.borrow(), side);
            if let Some(w) = ww.upgrade() {
                match side {
                    Side::Right => w.set_right_random(random),
                    Side::Left => w.set_left_random(random),
                }
                set_digits(&w, side, digit_order(phone, random));
            }
        };
        match side {
            Side::Right => win.on_right_toggle_random(cb),
            Side::Left => win.on_left_toggle_random(cb),
        }
    }

    {
        let cfg = cfg.clone();
        let ww = win.as_weak();
        let cb = move || {
            let (phone, random) = {
                let c = cfg.borrow();
                (cfg_phone(&c, side), cfg_random(&c, side))
            };
            if random {
                if let Some(w) = ww.upgrade() {
                    set_digits(&w, side, digit_order(phone, true));
                }
            }
        };
        match side {
            Side::Right => win.on_right_opened(cb),
            Side::Left => win.on_left_opened(cb),
        }
    }
}
