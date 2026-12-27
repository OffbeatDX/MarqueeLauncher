use super::games::toggle_favorite_at;
use super::launch::start_game;
use super::persist::persist_settings_weak;
use crate::config::is_dark_theme;
use crate::config::{self, Config};
use crate::state::State;
use crate::ui_model::*;
use crate::{
    monitor, touchbridge, AppWindow, Audio, MarqueeWindow, Prefs, QuickBind, Recap, Selection,
    Theme,
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use uuid::Uuid;

pub(crate) fn install(app: &AppWindow, st: &State) -> (slint::Timer, Rc<slint::Timer>) {
    let State { cfg, asio, .. } = st;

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
    // marquee mirrors (the launch, can-stop, theme, clock) is pushed by the slow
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
            if t.running() || !shown.get() {
                return;
            }
            if !streaming(&app) {
                if let Some(w) = win.borrow().as_ref() {
                    w.window().request_redraw();
                }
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
        let asio = asio.clone();
        let st = st.clone();
        let touch_bridge = touch_bridge.clone();
        let kick_redraw = kick_redraw.clone();
        let last_dark: Cell<Option<bool>> = Cell::new(None);
        let installed = Cell::new(false);
        let grid_installed = Cell::new(false);
        let wayland = crate::window_mode::is_wayland();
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
            // Before anything below can return: the launch is followed even
            // while there is no marquee to show it on, so one that comes back
            // mid-game names the game that is running.
            observe(&app, &st);
            let hide = |win: &RefCell<Option<MarqueeWindow>>| {
                if shown.get() {
                    if let Some(w) = win.borrow().as_ref() {
                        w.set_covers_enabled(false);
                        // Slint destroys the native Wayland surface on hide. Forget
                        // its output so the next show targets the current selection.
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
            // A layer surface that broke down makes way for a regular window.
            #[cfg(target_os = "linux")]
            if second_win
                .borrow()
                .as_ref()
                .is_some_and(|w| crate::layer_shell::has_failed(w.window()))
            {
                hide(&second_win);
                second_win.borrow_mut().take();
                grid_installed.set(false);
            }
            match snap.chosen.clone() {
                Some(m) => {
                    if second_win.borrow().is_none() {
                        *second_win.borrow_mut() = create_marquee_window(&app_weak, &st);
                        last_dark.set(None);
                        #[cfg(target_os = "linux")]
                        if let Some(w) = second_win.borrow().as_ref() {
                            if !crate::layer_shell::is_layered(w.window()) {
                                crate::x11_focus::refuse(w);
                            }
                        }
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
                        // Wayland owns the rect and reports no window position.
                        let drifted = !wayland
                            && placed
                            && shown.get()
                            && (w.window().position() != pos || w.window().size() != size);
                        if !wayland && (!placed || drifted) {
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
                        let live = sync(&app, w, &st).phase == Phase::Live;
                        w.set_warming(app.get_warming());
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
                        // Before the show, which opens the surface on this
                        // monitor, and on every tick: the compositor closes it
                        // when the monitor sleeps or is unplugged.
                        #[cfg(target_os = "linux")]
                        let layered = crate::layer_shell::is_layered(w.window());
                        #[cfg(target_os = "linux")]
                        if layered && crate::layer_shell::place(w.window(), &m) {
                            *last_mon.borrow_mut() = Some(m.clone());
                        }
                        let first_show = !shown.get();
                        if first_show {
                            w.set_covers_enabled(true);
                            let _ = w.show();
                            shown.set(true);
                            // Mapping the window can move/resize it (DPI reconciliation,
                            // preferred-size application) — assert the rect again now
                            // rather than waiting for the next tick to catch the drift.
                            if !wayland {
                                w.window().set_position(pos);
                                w.window().set_size(size);
                            }
                        }
                        // A new native window or hotplugged output may not be
                        // available until the next tick. Only cache a match.
                        #[cfg(target_os = "linux")]
                        if wayland
                            && !layered
                            && (first_show || !placed)
                            && crate::window_mode::linux::place_fullscreen(w.window(), Some(&m))
                        {
                            *last_mon.borrow_mut() = Some(m.clone());
                        }
                        if !installed.get() && touchbridge::install_main(&touch_bridge) {
                            installed.set(true);
                            log::info!(target: "touchbridge", "subclassed main window");
                        }
                        if !grid_installed.get()
                            && touchbridge::install_grid_window(w, &touch_bridge)
                        {
                            grid_installed.set(true);
                            log::info!(target: "touchbridge", "installed grid touch handler");
                        }
                        touch_bridge.update(true, primary, Some(m), Some(w.as_weak()), live);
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
            // The launch, can-stop and the theme reach the marquee as they change.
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

/// Where the launcher is with a game, as far as the marquee shows it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Nothing launching or running: the grid takes taps.
    Idle,
    /// A launch is being prepared and can still be called off; no game yet.
    Preparing,
    /// A session is up: waiting for its game to appear, or playing.
    Live,
}

/// The launch the marquee mirrors, kept apart from the window that shows it.
///
/// The window comes and goes (the second screen is switched off, its monitor
/// is unplugged, it is created late) and the launcher's focus moves on while a
/// game runs. Neither may change which game the card names, so the game is
/// taken once, when a launch is first seen, and held by id until it is over.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Mirror {
    ticket: Option<Uuid>,
    phase: Phase,
    /// Goes up with every launch. A Stop or Cancel control belongs to the
    /// launch it was drawn for and is refused once this has moved on.
    serial: i32,
    game: Option<Uuid>,
}

impl Mirror {
    const fn new() -> Self {
        Self {
            ticket: None,
            phase: Phase::Idle,
            serial: 0,
            game: None,
        }
    }

    /// Take in what the launcher reports now. `launching` names the game a
    /// launch is for, and is asked only when a new launch is first seen.
    fn observe(
        &mut self,
        preparing: bool,
        running: bool,
        launching: impl FnOnce() -> Option<Uuid>,
    ) {
        // A game that exists is the thing to show, and to stop.
        let next = if running {
            Phase::Live
        } else if preparing {
            Phase::Preparing
        } else {
            Phase::Idle
        };
        if next == self.phase {
            return;
        }
        match (self.phase, next) {
            (_, Phase::Idle) => self.game = None,
            // The session a preparation was for: still the same launch.
            (Phase::Preparing, Phase::Live) => {}
            // From idle, or straight from one launch into the next with the
            // moment between them unseen.
            _ => {
                self.serial = self.serial.wrapping_add(1);
                self.game = launching();
            }
        }
        self.phase = next;
    }
}

thread_local! {
    /// One per UI thread rather than per window: it has to outlive the window.
    static MIRROR: RefCell<Mirror> = const { RefCell::new(Mirror::new()) };
}

/// Preparation is tied to the selected row. Once spawned, the watcher ticket
/// and game ID below take precedence even if the marquee missed transitions.
fn launching_game(app: &AppWindow, st: &State) -> Option<Uuid> {
    let idx = focused_game_index(app, &st.view)?;
    st.cfg.borrow().library.games.get(idx).map(|g| g.id)
}

fn observe(app: &AppWindow, st: &State) -> Mirror {
    let active = if app.get_running() {
        st.pid_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|session| (session.ticket, session.game_id))
    } else {
        None
    };
    MIRROR.with(|m| {
        let mut m = m.borrow_mut();
        if let Some((ticket, game)) = active {
            if m.ticket != Some(ticket) {
                m.serial = m.serial.wrapping_add(1);
                m.ticket = Some(ticket);
                m.game = Some(game);
            }
            m.phase = Phase::Live;
            return *m;
        }
        m.ticket = None;
        m.observe(app.get_preparing(), app.get_running(), || {
            launching_game(app, st)
        });
        *m
    })
}

/// What a marquee control was drawn for, or what the launcher is doing now.
/// The two have to agree before a tap on that control is acted on.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Card {
    phase: Phase,
    serial: i32,
    /// Set while the session still waits for its game, when the control reads
    /// "Cancel wait" rather than "Stop game".
    waiting: slint::SharedString,
}

fn card_on(w: &MarqueeWindow) -> Card {
    Card {
        phase: if w.get_running() {
            Phase::Live
        } else if w.get_preparing() {
            Phase::Preparing
        } else {
            Phase::Idle
        },
        serial: w.get_session_serial(),
        waiting: w.get_waiting_label(),
    }
}

/// A tap on Stop. It ends a game, so the card that was tapped has to be the
/// session running now: the same launch, and still the same control (a
/// "Cancel wait" that has since become "Stop game" confirms nothing).
fn may_stop(tapped: &Card, now: &Card, can_stop: bool) -> bool {
    can_stop && now.phase == Phase::Live && tapped == now
}

/// A tap on Cancel during preparation. The launcher's `stop` calls off a
/// preparation but ends a game once there is one, so this only goes through
/// while that same preparation is pending and no session exists.
fn may_cancel(tapped: &Card, now: &Card, session: bool) -> bool {
    !session
        && now.phase == Phase::Preparing
        && tapped.phase == Phase::Preparing
        && tapped.serial == now.serial
}

/// Why a tile tap can't start a game right now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hold {
    /// A session is up or a launch is already being prepared.
    Busy,
    /// A panel or dialog on the main screen has the launcher.
    Dialog,
}

impl Hold {
    /// What the marquee says in place of "tap to launch". A launch in hand
    /// needs no note: it has a card of its own over the grid.
    fn note(self) -> &'static str {
        match self {
            Hold::Busy => "",
            Hold::Dialog => "Finish on the main screen to launch",
        }
    }
}

fn launch_hold(busy: bool, dialog: bool) -> Option<Hold> {
    if busy {
        Some(Hold::Busy)
    } else if dialog {
        Some(Hold::Dialog)
    } else {
        None
    }
}

fn hold_of(app: &AppWindow) -> Option<Hold> {
    let prefs = app.global::<Prefs>();
    launch_hold(
        app.get_running() || app.get_preparing(),
        overlay_open(app)
            || prefs.get_spice_updating()
            || app.global::<Selection>().get_confirm_open()
            || app.global::<QuickBind>().get_open(),
    )
}

/// Bring the marquee's view of the launch up to date with the launcher. The
/// only place it is written, whoever asks: the tick, a tap that needs the
/// truth before it acts, or the window when its inputs are flipped for it.
/// Returns what the marquee shows once this is done.
fn sync(app: &AppWindow, w: &MarqueeWindow, st: &State) -> Card {
    let m = observe(app, st);
    {
        // The card before the flag that reveals it, so the overlay never comes
        // up naming the game before. A game no longer in the library gets a
        // blank card rather than someone else's.
        let c = st.cfg.borrow();
        // A preparation becoming its session keeps the card it already has
        // (and the banner decoded for it). Any other launch than the one this
        // window last drew gets a fresh one, even for the same game again:
        // its stats are as of this launch.
        let handed_over = w.get_preparing() && m.phase == Phase::Live;
        if w.get_session_serial() != m.serial && !handed_over {
            clear_now_game(w);
        }
        let game = m
            .game
            .and_then(|id| c.library.games.iter().find(|g| g.id == id));
        match game {
            Some(ge) => show_now_game(w, &c, ge),
            None => clear_now_game(w),
        }
    }
    let live = m.phase == Phase::Live;
    w.set_session_serial(m.serial);
    w.set_preparing(m.phase == Phase::Preparing);
    w.set_running(live);
    w.set_elapsed(if live {
        super::session::elapsed_secs_now()
    } else {
        0
    });
    w.set_can_stop(app.get_can_stop());
    w.set_waiting_label(app.get_waiting_label());
    if !app.get_can_stop() {
        w.set_stop_armed(false);
    }
    w.set_hold_note(hold_of(app).map_or("", Hold::note).into());
    sync_search(app, w);
    Card {
        phase: m.phase,
        serial: m.serial,
        waiting: app.get_waiting_label(),
    }
}

/// [`sync`] for callers that only need the marquee brought up to date.
pub(crate) fn sync_session(app: &AppWindow, w: &MarqueeWindow, st: &State) {
    sync(app, w, st);
}

fn clear_now_game(w: &MarqueeWindow) {
    if w.get_now_game_id().is_empty() {
        return;
    }
    // Also drops the banner, and makes a decode still in flight miss.
    w.set_now_game_id(Default::default());
    w.set_now_game(Default::default());
}

fn show_now_game(w: &MarqueeWindow, c: &Config, ge: &config::GameEntry) {
    // Show the tile immediately without art, then decode the banner (up to 1600px) on a
    // worker and patch it in. Decoding on the event loop here stalls the frame at the exact
    // moment a game launches.
    let want = ge.id.to_string();
    if w.get_now_game_id().as_str() == want {
        return; // already this launch's card
    }
    w.set_now_game_id(want.as_str().into());
    w.set_now_game(to_ui_game_no_art(c, ge));
    let source = banner_path(ge).to_string();
    if source.trim().is_empty() {
        return;
    }
    let ww = w.as_weak();
    std::thread::spawn(move || {
        let Some((px, _)) = cached_pixels(&source, BANNER_MAX_EDGE) else {
            return;
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(w) = ww.upgrade() else { return };
            let mut g = w.get_now_game();
            if w.get_now_game_id().as_str() != want {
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
/// subscreen; leaving it or starting a launch puts them away again.
pub(crate) fn sync_search(app: &AppWindow, w: &MarqueeWindow) {
    let text = app.get_search_text();
    if w.get_search_text() != text {
        w.set_search_text(text);
    }
    let want_open = !app.get_running() && !app.get_preparing() && app.get_search_focused();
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
            // Nothing can launch just now: keep the search as it is rather
            // than close it for a tap that would be refused.
            if app_weak
                .upgrade()
                .is_some_and(|app| hold_of(&app).is_some())
            {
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
    asio: &std::sync::Arc<marquee_asio_shared::SharedSettings>,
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
    #[cfg(target_os = "linux")]
    let win = crate::layer_shell::for_marquee(MarqueeWindow::new).ok()?;
    #[cfg(not(target_os = "linux"))]
    let win = MarqueeWindow::new().ok()?;
    let has_keypad = crate::keypad::available();
    win.set_has_keypad(has_keypad);
    let inject_keys = has_keypad
        && !app_weak
            .upgrade()
            .is_some_and(|app| crate::ui_model::audio::is_headless(&app));
    if inject_keys {
        crate::keypad::warm();
    }
    win.global::<Theme>()
        .set_font_ui(crate::chrome::ui_font().into());
    win.on_cover_range(crate::ui_model::set_marquee_cover_range);
    win.set_games(ModelRc::from(view.model.clone()));
    if let Some(app) = app_weak.upgrade() {
        win.set_warming(app.get_warming());
        // A window created mid-game starts on that game's card.
        sync_session(&app, &win, st);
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

    // Closing the marquee asks the launcher to exit the way its own close
    // button does (kiosk PIN, a game still running, unsaved changes). Until
    // that goes through, both windows and the event loop stay up.
    {
        let aw = app_weak.clone();
        win.window().on_close_requested(move || {
            if let Some(app) = aw.upgrade() {
                crate::wiring::exit::request(&app);
            }
            slint::CloseRequestResponse::KeepWindowShown
        });
    }

    // The window's own session inputs changed, whoever set them: derive the
    // card from the launcher rather than trust that it was pushed to match.
    {
        let aw = app_weak.clone();
        let win_weak = win.as_weak();
        let st = st.clone();
        win.on_resync(move || {
            if let (Some(app), Some(w)) = (aw.upgrade(), win_weak.upgrade()) {
                sync_session(&app, &w, &st);
            }
        });
    }

    {
        let aw = app_weak.clone();
        let mirror = win.as_weak();
        let st = st.clone();
        win.on_stop(move || {
            let (Some(app), Some(w)) = (aw.upgrade(), mirror.upgrade()) else {
                return;
            };
            // Judged against the launcher as it is now, not as the marquee last
            // drew it: a tap on an out-of-date control (another session's Stop,
            // a Cancel wait that has become Stop) must never end a game.
            let tapped = card_on(&w);
            let now = sync(&app, &w, &st);
            if may_stop(&tapped, &now, app.get_can_stop()) {
                app.invoke_stop();
            } else {
                w.set_stop_armed(false);
                app.invoke_mirror_changed();
            }
        });
    }

    {
        let aw = app_weak.clone();
        let mirror = win.as_weak();
        let st = st.clone();
        win.on_cancel_launch(move || {
            let (Some(app), Some(w)) = (aw.upgrade(), mirror.upgrade()) else {
                return;
            };
            let tapped = card_on(&w);
            let now = sync(&app, &w, &st);
            let session = st
                .pid_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_some();
            if may_cancel(&tapped, &now, session) {
                app.invoke_stop();
                sync_session(&app, &w, &st);
            }
        });
    }

    if inject_keys {
        wire_keypad(&win, app_weak, cfg, Side::Right);
        wire_keypad(&win, app_weak, cfg, Side::Left);
    }
    // With search open and no game running, the on-screen keyboard filters the
    // launcher locally. Only standalone keyboard input needs OS key injection.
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
            if inject_keys && vk != 0 {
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
        let st = st.clone();
        win.on_search_toggled(move |open| {
            if open {
                let Some(app) = aw.upgrade() else { return };
                // Search ends in a launch and takes the main window's typing
                // focus: not during a launch, nor from under a dialog there.
                if hold_of(&app).is_some() {
                    if let Some(w) = win_weak.upgrade() {
                        w.set_search_open(false);
                        sync_session(&app, &w, &st);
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
            let w = win_weak.upgrade();
            let resync = |app: &AppWindow| {
                if let Some(w) = &w {
                    sync_session(app, w, &st);
                }
            };
            // A touch here is input to the launcher: it ends attract mode as a
            // tap on the main window would, and like that tap does no more.
            // Then nothing launches under a session, a preparation, a dialog
            // on the main screen or the launcher closing. A refused tap brings
            // the marquee up to date, so it shows why instead of doing nothing.
            if crate::attract::intercept(&app) || hold_of(&app).is_some() {
                resync(&app);
                return;
            }
            let Some(config_idx) = view.source_index(idx) else {
                return;
            };
            // The recap is a card, not a question: a tile tapped while it is
            // up launches, as it always has.
            app.global::<Recap>().set_shown(false);
            clear_search(&app, &view);
            app.invoke_unfocus_search();
            // The launcher starts the game in focus, so without this tile in
            // focus there is nothing to start (it would be some other game).
            let Some(pos) = view.display_of(config_idx) else {
                resync(&app);
                return;
            };
            app.set_focused_index(pos);
            start_game(&app, &aw, &st, false);
            if let Some(w) = &w {
                // Leave search: the shared query was just cleared above.
                w.set_search_open(false);
                w.set_search_text(Default::default());
            }
            // Whether that began a preparation or was refused is already
            // decided; the marquee shows which, from the launcher's own state.
            resync(&app);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{LaunchPhase, Running};

    fn card(phase: Phase, serial: i32, waiting: &str) -> Card {
        Card {
            phase,
            serial,
            waiting: waiting.into(),
        }
    }

    /// A session as the launch code installs it. Nothing here sends a stop,
    /// so the receiving end is dropped.
    fn session(game_id: Uuid) -> Running {
        let (stop, _) = std::sync::mpsc::channel();
        Running {
            game_id,
            ticket: Uuid::new_v4(),
            phase: LaunchPhase::Playing,
            stop,
            can_stop: true,
            restore_rotation: None,
        }
    }

    /// A launcher with two games, the first in focus, and no launch wiring:
    /// `stop` does whatever the test installs.
    fn launcher() -> (AppWindow, State, Uuid, Uuid) {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        crate::ui_model::audio::set_headless(&app);
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let mut cfg = Config::default();
        for id in [a, b] {
            cfg.library.games.push(config::GameEntry {
                id,
                generic: true,
                ..Default::default()
            });
        }
        let st = State::with_volume(cfg, marquee_asio_shared::SharedSettings::inert(), None);
        *st.view.map.borrow_mut() = vec![0, 1];
        app.set_focused_index(0);
        (app, st, a, b)
    }

    fn set_session(st: &State, session: Option<Running>) {
        *st.pid_state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = session;
    }

    #[test]
    fn the_card_keeps_the_launched_game_when_the_focus_moves_on() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let mut m = Mirror::new();
        m.observe(true, false, || Some(a));
        assert_eq!((m.phase, m.game, m.serial), (Phase::Preparing, Some(a), 1));
        // Through the hand-over and the session the focus is never asked again.
        m.observe(true, false, || panic!("already has its game"));
        m.observe(false, true, || panic!("already has its game"));
        m.observe(false, true, || panic!("already has its game"));
        assert_eq!((m.phase, m.game, m.serial), (Phase::Live, Some(a), 1));
        m.observe(false, false, || panic!("idle names no game"));
        assert_eq!((m.phase, m.game, m.serial), (Phase::Idle, None, 1));
        m.observe(false, true, || Some(b));
        assert_eq!((m.phase, m.game, m.serial), (Phase::Live, Some(b), 2));
    }

    #[test]
    fn a_launch_first_seen_after_the_marquee_comes_back_is_a_new_launch() {
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        let mut m = Mirror::new();
        m.observe(false, true, || Some(a));
        // Detached while `a` ended and `b` began: the idle moment went unseen.
        m.observe(true, false, || Some(b));
        assert_eq!((m.phase, m.game, m.serial), (Phase::Preparing, Some(b), 2));
        // Called off: the launch is over, and that is not a new one.
        m.observe(false, false, || None);
        assert_eq!((m.phase, m.game, m.serial), (Phase::Idle, None, 2));
    }

    #[test]
    fn a_game_that_exists_outranks_a_preparation_and_an_unknown_game_stays_unknown() {
        let mut m = Mirror::new();
        m.observe(true, true, || None);
        assert_eq!((m.phase, m.game), (Phase::Live, None));
    }

    #[test]
    fn stop_needs_the_tapped_card_to_be_the_session_running_now() {
        let live = card(Phase::Live, 3, "");
        assert!(may_stop(&live, &live, true));
        assert!(!may_stop(&live, &live, false), "the launcher can't stop it");
        assert!(
            !may_stop(&live, &card(Phase::Live, 4, ""), true),
            "another session took its place"
        );
        assert!(!may_stop(&live, &card(Phase::Idle, 3, ""), true));
        assert!(!may_stop(&card(Phase::Preparing, 3, ""), &live, true));
        // "Cancel wait" and "Stop game" are different controls.
        let waiting = card(Phase::Live, 3, "WAITING FOR STEAM");
        assert!(may_stop(&waiting, &waiting, true));
        assert!(!may_stop(&waiting, &live, true));
        assert!(!may_stop(&live, &waiting, true));
    }

    #[test]
    fn cancel_only_reaches_the_preparation_it_was_drawn_for() {
        let prep = card(Phase::Preparing, 5, "");
        assert!(may_cancel(&prep, &prep, false));
        assert!(
            !may_cancel(&prep, &card(Phase::Live, 5, ""), false),
            "the game started: stop would end it"
        );
        assert!(!may_cancel(&prep, &prep, true), "a session exists");
        assert!(!may_cancel(&prep, &card(Phase::Preparing, 6, ""), false));
        assert!(!may_cancel(&prep, &card(Phase::Idle, 5, ""), false));
        assert!(!may_cancel(&card(Phase::Live, 5, ""), &prep, false));
    }

    #[test]
    fn quick_launch_is_held_while_busy_or_behind_a_dialog() {
        assert_eq!(launch_hold(false, false), None);
        assert_eq!(launch_hold(true, false), Some(Hold::Busy));
        assert_eq!(launch_hold(false, true), Some(Hold::Dialog));
        assert_eq!(launch_hold(true, true), Some(Hold::Busy));
        // A launch in hand shows its own card; a dialog is said in words.
        assert!(Hold::Busy.note().is_empty());
        assert!(!Hold::Dialog.note().is_empty());
    }

    #[test]
    fn a_running_session_names_its_own_game_whatever_is_in_focus() {
        let (app, st, a, b) = launcher();
        // Focus sits on `a`; the session that is up is for `b`.
        set_session(&st, Some(session(b)));
        app.set_running(true);
        let first = observe(&app, &st);
        assert_eq!((first.phase, first.game), (Phase::Live, Some(b)));
        app.set_focused_index(1);
        assert_eq!(observe(&app, &st), first, "seen again: the same launch");
        // Another session of the same game, the gap between them unseen.
        set_session(&st, Some(session(b)));
        let second = observe(&app, &st);
        assert_eq!(second.game, Some(b));
        assert_ne!(second.serial, first.serial);
        set_session(&st, None);
        app.set_running(false);
        let idle = observe(&app, &st);
        assert_eq!((idle.phase, idle.game), (Phase::Idle, None));
        // With no session behind it, a launch is the game in focus when seen.
        app.set_focused_index(0);
        app.set_preparing(true);
        assert_eq!(observe(&app, &st).game, Some(a));
        app.set_focused_index(1);
        assert_eq!(observe(&app, &st).game, Some(a));
    }

    #[test]
    fn stale_cancel_and_stop_taps_never_reach_the_launcher() {
        let (app, st, a, b) = launcher();
        let stops = Rc::new(Cell::new(0));
        {
            let stops = stops.clone();
            app.on_stop(move || stops.set(stops.get() + 1));
        }
        let w = create_marquee_window(&app.as_weak(), &st).unwrap();

        app.set_preparing(true);
        sync_session(&app, &w, &st);
        assert!(w.get_preparing() && !w.get_running());
        assert_eq!(w.get_now_game_id().as_str(), a.to_string());
        w.invoke_cancel_launch();
        assert_eq!(stops.get(), 1, "a pending preparation is called off");

        // The game starts before the marquee hears of it. The same `stop`
        // would now end it, so the tap only brings the card up to date.
        app.set_preparing(false);
        set_session(&st, Some(session(a)));
        app.set_running(true);
        w.invoke_cancel_launch();
        assert_eq!(stops.get(), 1);
        assert!(w.get_running() && !w.get_preparing());
        assert_eq!(w.get_now_game_id().as_str(), a.to_string());

        w.invoke_stop();
        assert_eq!(stops.get(), 2, "the session on the card is stopped");

        // Another session takes its place under an armed Stop.
        set_session(&st, Some(session(b)));
        w.set_stop_armed(true);
        w.invoke_stop();
        assert_eq!(stops.get(), 2);
        assert!(!w.get_stop_armed());
        assert_eq!(w.get_now_game_id().as_str(), b.to_string());

        // Over: the card goes with it.
        set_session(&st, None);
        app.set_running(false);
        sync_session(&app, &w, &st);
        assert!(!w.get_running() && w.get_now_game_id().is_empty());
        w.invoke_stop();
        assert_eq!(stops.get(), 2);
    }

    #[test]
    fn a_tile_tap_starts_nothing_while_the_launcher_is_held() {
        let (app, st, ..) = launcher();
        let w = create_marquee_window(&app.as_weak(), &st).unwrap();

        app.set_settings_open(true);
        w.invoke_tile_launched(1);
        assert_eq!(w.get_hold_note().as_str(), Hold::Dialog.note());
        w.set_search_open(true);
        w.invoke_search_toggled(true);
        assert!(!w.get_search_open(), "nor does search open under a dialog");
        app.set_settings_open(false);

        app.set_preparing(true);
        w.invoke_tile_launched(1);
        assert!(w.get_preparing() && w.get_hold_note().is_empty());

        // A tap that goes ahead focuses its tile first: none of these did.
        assert_eq!(app.get_focused_index(), 0);
        assert!(!app.get_running());
    }
}
