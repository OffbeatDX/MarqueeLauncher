mod hints;
mod image;
mod input_fmt;
mod panel_nav;
mod projection;

pub(crate) use hints::{note_origin, refresh_hints};
pub(crate) use image::*;
pub(crate) use input_fmt::*;
pub(crate) use panel_nav::settings_layout_changed;
pub(crate) use projection::*;

use crate::config::{self, is_dark_theme, Config, THEME_LIGHT};
use crate::state::View;
use crate::{
    gamepad, AppWindow, Audio, Chip, Controls, Game, GameKind, GuardedAction, Kiosk, Prefs,
    QuickBind, Recap, Selection, Theme, Toast, ToastKind,
};
use slint::{Color, ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::path::Path;
use std::rc::Rc;

/// True while a panel or dialog is up: nav and accept drive it instead of
/// the carousel.
pub(crate) fn overlay_open(app: &AppWindow) -> bool {
    app.get_settings_open()
        || app.get_controls_open()
        || app.get_server_editor_open()
        || app.get_game_editor_open()
        || app.get_stats_open()
        || app.get_scan_open()
        || app.get_steam_import_open()
        || app.get_pin_open()
        || app.get_migration_offer()
}

pub(crate) fn attract_blocked(app: &AppWindow) -> bool {
    app.get_running()
        || app.global::<Prefs>().get_spice_updating()
        || overlay_open(app)
        || app.global::<Recap>().get_shown()
        || app.global::<Selection>().get_confirm_open()
        || app.global::<QuickBind>().get_open()
}

/// Run one keyboard or controller action. `origin` says where it came from:
/// whether it has ↑/↓ bound decides what ←/→ do in panels.
pub(crate) fn apply_action(app: &AppWindow, action: gamepad::Action, origin: &gamepad::Origin) {
    if app.get_running() || app.global::<Prefs>().get_spice_updating() {
        return;
    }
    // The press that ends attract mode only brings the library back.
    if crate::attract::intercept(app) {
        return;
    }
    use gamepad::Action::*;
    // Quick-bind is capturing from its pad and drives itself. Another,
    // already bound pad (or the keyboard) can only back out of it; nothing
    // reaches the screens behind.
    if app.global::<QuickBind>().get_open() {
        if matches!(action, Back) {
            app.global::<QuickBind>().invoke_dismiss();
        }
        return;
    }
    // The remove dialog has the input: ←/→ (or ↑/↓) pick Cancel or Remove,
    // Launch presses the picked one, Back cancels. It opens on Cancel, so a
    // stray press never deletes. Nothing reaches the library behind it.
    let selection = app.global::<Selection>();
    if selection.get_confirm_open() {
        match action {
            Back => selection.set_confirm_open(false),
            NavLeft | NavUp => selection.set_confirm_focus(0),
            NavRight | NavDown => selection.set_confirm_focus(1),
            Launch => {
                if selection.get_confirm_focus() == 1 {
                    selection.invoke_confirm_remove();
                } else {
                    selection.set_confirm_open(false);
                }
            }
            _ => {}
        }
        return;
    }
    // Controls is waiting for a bind's new input: Back cancels the wait,
    // nothing else acts.
    if panel_nav::controls_capture_takes(app, matches!(action, Back)) {
        return;
    }
    // The session recap closes on the first press, which does nothing else,
    // except Launch, which also plays the game again.
    let recap = app.global::<Recap>();
    if recap.get_shown() && !overlay_open(app) {
        recap.set_shown(false);
        if !matches!(action, Launch) {
            return;
        }
    }
    let overlay = overlay_open(app);
    let wizard = app.get_show_wizard() && !overlay;
    let welcome = app.get_welcome();
    let search_active = !app.get_search_text().is_empty();
    let no_match = !overlay
        && !welcome
        && !wizard
        && games_len(app) == 0
        && (search_active || app.get_filter_active());
    let on_add =
        !overlay && !welcome && !wizard && !no_match && app.get_focused_index() >= games_len(app);
    let add_focus = app.get_add_focus();
    match action {
        NavLeft => step(app, -1, false, origin.vertical),
        NavRight => step(app, 1, false, origin.vertical),
        NavUp => step_vertical(app, -1),
        NavDown => step_vertical(app, 1),
        PageLeft => step(app, -1, true, origin.vertical),
        PageRight => step(app, 1, true, origin.vertical),
        Launch => {
            if wizard {
                app.invoke_wizard_activate(app.get_wizard_focus());
            } else if overlay {
                panel_nav::accept(app, origin);
            } else if welcome {
                app.invoke_activate_welcome_card(app.get_welcome_focus());
            } else if no_match {
                app.invoke_filter_chip("clear".into());
            } else if on_add {
                app.invoke_activate_welcome_card(add_focus);
            } else {
                app.invoke_launch();
            }
        }
        Config => {
            if !overlay && !app.get_running() {
                app.global::<Kiosk>().invoke_guarded(GuardedAction::Config);
            }
        }
        Edit => {
            if !overlay {
                app.global::<Kiosk>().invoke_guarded(GuardedAction::Edit);
            }
        }
        Folder => {
            if !overlay {
                app.global::<Kiosk>().invoke_guarded(GuardedAction::Folder);
            }
        }
        MoveLeft => {
            if !overlay {
                app.invoke_move_game(-1);
            }
        }
        MoveRight => {
            if !overlay {
                app.invoke_move_game(1);
            }
        }
        Back => {
            if panel_nav::back_release(app) {
                // Let go of a grabbed volume slider, or drop a select's
                // pending value; Settings stays open.
            } else if app.get_pin_open() {
                app.set_pin_open(false);
            } else if app.get_scan_open() {
                app.set_scan_open(false);
            } else if app.get_steam_import_open() {
                app.set_steam_import_open(false);
            } else if app.get_stats_open() {
                app.set_stats_open(false);
            } else if app.get_game_editor_open() {
                app.set_game_editor_open(false);
            } else if app.get_server_editor_open() {
                app.set_server_editor_open(false);
            } else if app.get_controls_open() {
                app.set_controls_open(false);
            } else if app.get_settings_open() {
                app.set_settings_open(false);
            } else if app.get_show_wizard() {
                app.invoke_wizard_back();
            } else if selection.get_count() > 0 {
                selection.invoke_clear();
            } else if search_active || app.get_filter_active() {
                app.invoke_filter_chip("clear".into());
            }
        }
        Favorite => {
            if in_library(app) && !on_add {
                app.invoke_toggle_favorite();
            }
        }
        Select => {
            if in_library(app) && !on_add {
                selection.invoke_toggle(app.get_focused_index());
            }
        }
        Remove => {
            if in_library(app) && (selection.get_count() > 0 || !on_add) {
                app.global::<Kiosk>().invoke_guarded(GuardedAction::Remove);
            }
        }
        Settings => {
            if app.get_settings_open() {
                app.set_settings_open(false);
            } else {
                app.global::<Kiosk>()
                    .invoke_guarded(GuardedAction::Settings);
            }
        }
        Controls => {
            if app.get_controls_open() {
                app.set_controls_open(false);
            } else {
                app.global::<Kiosk>()
                    .invoke_guarded(GuardedAction::Controls);
            }
        }
        Stats => {
            if app.get_stats_open() {
                app.set_stats_open(false);
            } else {
                app.invoke_open_stats();
            }
        }
        Fullscreen => app
            .global::<Kiosk>()
            .invoke_guarded(GuardedAction::Fullscreen),
        Search => {
            if !overlay {
                app.invoke_focus_search();
            }
        }
    }
}

/// The carousel has the input: no panel, wizard or welcome hub over it, and
/// a search that matched something.
fn in_library(app: &AppWindow) -> bool {
    !overlay_open(app) && !app.get_show_wizard() && !app.get_welcome() && games_len(app) > 0
}

fn games_len(app: &AppWindow) -> i32 {
    app.get_games().row_count() as i32
}

/// The first-run wizard and the empty-library welcome hub are short rows of
/// buttons and cards: any direction steps through them. True when one of
/// them took the move.
fn step_hub(app: &AppWindow, delta: i32) -> bool {
    if app.get_show_wizard() && !overlay_open(app) {
        let last = app.get_wizard_slots() - 1;
        let cur = app.get_wizard_focus();
        let next = (cur + delta).clamp(0, last);
        if next != cur {
            app.set_wizard_focus(next);
            crate::sound::tick();
        }
    } else if app.get_welcome() && !overlay_open(app) {
        let last = app.get_welcome_card_count() - 1;
        let cur = app.get_welcome_focus();
        let next = (cur + delta).clamp(0, last);
        if next != cur {
            app.set_welcome_focus(next);
            crate::sound::tick();
        }
    } else {
        return false;
    }
    true
}

/// Where controller focus is inside the open panel or dialog. A step that
/// changes it ticks, like a step along the library rail; one that runs into
/// the end of a list stays quiet.
fn panel_focus(app: &AppWindow) -> impl PartialEq {
    let nav = app.global::<crate::Nav>();
    (
        (
            nav.get_settings(),
            nav.get_settings_row(),
            nav.get_settings_pending(),
            nav.get_game_editor(),
            nav.get_server_editor(),
        ),
        (nav.get_scan(), nav.get_steam(), nav.get_pin()),
        (
            nav.get_controls(),
            nav.get_controls_pad(),
            nav.get_controls_action(),
        ),
    )
}

/// Run a panel navigation step, ticking if it moved the focus.
fn panel_step_with_tick(app: &AppWindow, step: impl FnOnce()) {
    let before = panel_focus(app);
    step();
    if panel_focus(app) != before {
        crate::sound::tick();
    }
}

/// ↑/↓: between controls in a panel or dialog, and through the wizard and
/// the welcome hub. The carousel is a single row, so it ignores them.
fn step_vertical(app: &AppWindow, delta: i32) {
    if step_hub(app, delta) {
        return;
    }
    if overlay_open(app) {
        panel_step_with_tick(app, || panel_nav::up_down(app, delta));
    }
}

/// Nav (`page` false) and page (`page` true) moves. Whatever owns the input
/// takes them: the first-run wizard, an open panel or dialog (see
/// `panel_nav::left_right` and `page`), the empty-library
/// welcome hub, the add screen's path cards past the last tile, or the
/// carousel (pages jump five).
fn step(app: &AppWindow, delta: i32, page: bool, vertical: bool) {
    if step_hub(app, delta) {
        return;
    }
    if overlay_open(app) {
        panel_step_with_tick(app, || {
            if page {
                panel_nav::page(app, delta);
            } else {
                panel_nav::left_right(app, delta, vertical);
            }
        });
    } else {
        let n = games_len(app);
        let i = app.get_focused_index();
        let add_focus = app.get_add_focus();
        // Past the last tile the carousel shows the add screen's path cards: keep
        // stepping right through them, and step left off the first one back into
        // the carousel. Mirrors `add-focus` / `on-add` in app.slint.
        if i >= n && (delta > 0 || add_focus > 0) {
            let last = app.get_welcome_card_count() - 1;
            let next = (add_focus + delta.signum()).clamp(0, last);
            if next != add_focus {
                app.set_add_focus(next);
                crate::sound::tick();
            }
        } else {
            let jump = if page { 5 } else { 1 };
            let next = (i + delta * jump).clamp(0, n);
            // The user's own step, so it ticks; attract mode, rebuilds and
            // the initial load set the index directly and stay quiet.
            if next != i {
                app.set_focused_index(next);
                crate::sound::tick();
            }
        }
    }
}

pub(crate) fn focused_game_index(app: &AppWindow, view: &View) -> Option<usize> {
    view.source_index(app.get_focused_index())
}

pub(crate) fn clear_search(app: &AppWindow, view: &View) {
    view.search.borrow_mut().clear();
    app.set_search_text(SharedString::new());
    view.rebuild();
}

/// A Slint list model of strings.
pub(crate) fn string_model<S: Into<SharedString>>(
    items: impl IntoIterator<Item = S>,
) -> ModelRc<SharedString> {
    ModelRc::from(Rc::new(VecModel::from(
        items
            .into_iter()
            .map(Into::into)
            .collect::<Vec<SharedString>>(),
    )))
}

pub(crate) fn apply_config(
    app: &AppWindow,
    view: &View,
    cfg: &Config,
    asio: &marquee_asio_shared::SharedSettings,
) {
    let games: Vec<Game> = cfg
        .library
        .games
        .iter()
        .map(|g| to_ui_game_no_art(cfg, g))
        .collect();
    view.games.set_vec(games);
    refresh_servers(app, cfg, &view.games);
    view.rebuild();
    let n = view.model.row_count() as i32;
    app.set_focused_index(app.get_focused_index().clamp(0, n));

    let s = &cfg.settings;
    let prefs = app.global::<Prefs>();
    prefs.set_spice_version(config::cache_version().unwrap_or_default().into());
    prefs.set_theme_names(string_model(THEME_NAMES.iter().copied()));
    prefs.set_theme_index(if s.theme == THEME_LIGHT { 1 } else { 0 });
    prefs.set_sort_names(string_model(SORT_NAMES.iter().copied()));
    prefs.set_sort_index(crate::state::SortMode::from_str(&s.sort_mode).index());
    prefs.set_zoom_names(string_model(crate::zoom::labels()));
    prefs.set_zoom_index(crate::zoom::index_of(s.ui_zoom));
    // Index 0 is "Automatic"; the stored monitor is -1 for it.
    prefs.set_monitor_index(if s.second_screen_monitor < 0 {
        0
    } else {
        s.second_screen_monitor + 1
    });
    prefs.set_update_before(s.update_before_launch);
    prefs.set_include_pre(s.include_pre_releases);
    prefs.set_fullscreen(s.fullscreen);
    prefs.set_second_screen(s.second_screen);
    prefs.set_second_screen_no_touch(s.second_screen_no_touch);
    prefs.set_touch_routing(s.touch_routing);
    prefs.set_touch_routing_available(crate::touchroute::available());
    prefs.set_attract(s.attract);
    prefs.set_attract_shuffle(s.attract_shuffle);
    prefs.set_autostart(crate::autostart::is_enabled(
        crate::autostart::LAUNCHER_VALUE,
    ));
    prefs.set_relaunch_crash(s.relaunch_on_crash);

    let kiosk = app.global::<Kiosk>();
    kiosk.set_has_pin(!s.kiosk_pin.is_empty());
    kiosk.set_unlock_options(string_model(
        crate::wiring::pin::UNLOCK_CHOICES
            .iter()
            .map(|&(_, label)| label),
    ));
    kiosk.set_unlock_index(crate::wiring::pin::secs_to_index(s.kiosk_unlock_secs));
    kiosk.set_pad_error("".into());
    kiosk.set_settings_error("".into());
    kiosk.set_entry_len(0);

    app.global::<Theme>().set_dark(is_dark_theme(&s.theme));
    app.global::<Theme>()
        .set_font_mono(crate::platform::mono_font().into());
    apply_platform(app);
    app.global::<Controls>()
        .set_elevated(crate::launch::is_elevated());
    set_force_stop_display(app, &s.force_stop_hotkey);

    refresh_kb_models_only(app, cfg);
    refresh_pad_models_only(app, cfg);
    refresh_hints(app, cfg);
    rebuild_chips(app, view, cfg);
    apply_audio(app, &asio.get());
    crate::wiring::sounds::apply(app, s);
}

/// Project the Marquee ASIO settings + registration state into the settings
/// panel. Re-enumerates audio endpoints each call (startup, reload, after
/// audio-setting changes, and when the tray app changes something) — cheap, and
/// keeps the pickers current.
pub(crate) fn apply_audio(app: &AppWindow, asio: &marquee_asio_shared::AsioSettings) {
    let audio = app.global::<Audio>();
    let devs = crate::audiodev::snapshot();
    // The loopback renders to a virtual input (render endpoint), so it lists the
    // same render devices — the user picks CABLE Input / Voicemeeter Input.
    audio.set_mirror_options(string_model(crate::audiodev::mirror_options(&devs)));
    audio.set_mirror_index(if asio.mirror_enabled {
        crate::audiodev::index_of(&devs, &asio.mirror_device_id)
    } else {
        0
    });

    // The downstream ASIO driver the game's audio is passed through to.
    let drivers = crate::asio_reg::list_downstream_drivers();
    audio.set_driver_index(
        drivers
            .iter()
            .position(|d| *d == asio.output_asio_driver)
            .map_or(-1, |p| p as i32),
    );
    audio.set_driver_options(string_model(drivers));

    let buffers = marquee_asio_shared::BUFFER_CHOICES;
    audio.set_buffer_options(string_model(buffers.iter().map(|&frames| {
        if frames == 0 {
            "Auto".to_string()
        } else {
            frames.to_string()
        }
    })));
    audio.set_buffer_index(
        buffers
            .iter()
            .position(|&f| f == asio.buffer_frames)
            .unwrap_or(0) as i32,
    );

    let cap = marquee_asio_shared::volume::MAX_PERCENT;
    audio.set_output_volume(asio.output_volume.min(cap) as i32);
    audio.set_loopback_volume(asio.loopback_volume.min(cap) as i32);

    refresh_asio_reg_status(app);
}

/// Registration status + last-session line only — needs no `Config`, so the
/// post-register worker thread can request it from the event loop directly.
pub(crate) fn refresh_asio_reg_status(app: &AppWindow) {
    use crate::asio_reg::RegStatus;
    let audio = app.global::<Audio>();
    let status = crate::asio_reg::status();
    audio.set_available(status != RegStatus::Unavailable);
    audio.set_reg_status(status.label_with_owner().into());
    audio.set_reg_action(
        match &status {
            RegStatus::NotRegistered => "Install",
            RegStatus::Stale(_) => "Update",
            _ => "",
        }
        .into(),
    );
    audio.set_registered(status.is_registered());

    let last = std::fs::read_to_string(marquee_asio_shared::status_path())
        .ok()
        .and_then(|s| serde_json::from_str::<marquee_asio_shared::AsioStatus>(&s).ok())
        .and_then(|s| s.summary())
        .unwrap_or_default();
    audio.set_last_session(last.into());
}

/// What this build can do, and the copy that differs by OS (`Platform` in
/// stores.slint, whose defaults are the Windows values).
fn apply_platform(app: &AppWindow) {
    use crate::platform as p;
    let g = app.global::<crate::Platform>();
    g.set_has_asio(p::HAS_ASIO);
    g.set_has_arcade(p::HAS_ARCADE);
    g.set_has_subscreen(p::HAS_SUBSCREEN);
    g.set_has_rotation(p::HAS_ROTATION);
    g.set_has_sounds(p::HAS_SOUNDS);
    g.set_autostart_label(p::AUTOSTART_LABEL.into());
    g.set_program_hint(p::PROGRAM_HINT.into());
    g.set_program_placeholder(p::PROGRAM_PLACEHOLDER.into());
    g.set_process_placeholder(p::PROCESS_PLACEHOLDER.into());
}

pub(crate) fn rebuild_chips(app: &AppWindow, view: &View, cfg: &Config) {
    let f = view.filter.borrow();
    let mut chips: Vec<Chip> = Vec::new();
    let games = &cfg.library.games;
    if games.is_empty() && !view.is_filtered() {
        app.set_filter_chips(ModelRc::from(Rc::new(VecModel::from(chips))));
        app.set_filter_active(false);
        return;
    }

    let has_favorites = games.iter().any(|g| g.favorite);
    if has_favorites || f.favorites {
        chips.push(Chip {
            id: "fav".into(),
            label: "★ Favorites".into(),
            active: f.favorites,
            tint: Color::from_rgb_u8(
                config::FAVORITE_RGB.0,
                config::FAVORITE_RGB.1,
                config::FAVORITE_RGB.2,
            ),
        });
    }

    let kind_defs = [
        ("kind:spice", "spice2x", GameKind::Spice, (0x4d, 0x7b, 0xff)),
        (
            "kind:sega",
            "segatools",
            GameKind::Segatools,
            (0x00, 0xc2, 0x9a),
        ),
        ("kind:steam", "Steam", GameKind::Steam, (0x66, 0xa8, 0xff)),
        (
            "kind:generic",
            "Generic",
            GameKind::Generic,
            (0x5a, 0x7a, 0x8e),
        ),
    ];
    let present_kinds: Vec<GameKind> = kind_defs
        .iter()
        .filter(|(_, _, kind, _)| games.iter().any(|g| game_kind(g) == *kind))
        .map(|(_, _, kind, _)| *kind)
        .collect();
    // Only show kind chips when more than one kind exists in the library (or
    // when a kind filter is currently active), avoiding dead zero-count tabs.
    for (id, label, kind, rgb) in kind_defs {
        let active = f.kind == Some(kind);
        if !active && (present_kinds.len() <= 1 || !present_kinds.contains(&kind)) {
            continue;
        }
        chips.push(Chip {
            id: id.into(),
            label: label.into(),
            active,
            tint: Color::from_rgb_u8(rgb.0, rgb.1, rgb.2),
        });
    }
    let mut seen: Vec<(String, Rgb)> = Vec::new();
    for g in games {
        // Spice games always contribute a series chip (first-word fallback included);
        // other kinds only when the name matches a known series, so e.g. a generic
        // IIDX build gets the IIDX chip without every Steam game minting junk chips.
        let entry = if !g.is_spice() {
            known_series(&g.name)
        } else {
            Some(series_info(&g.name))
        };
        let Some((label, rgb)) = entry else { continue };
        if !seen.iter().any(|(l, _)| *l == label) {
            seen.push((label, rgb));
        }
    }
    for (label, rgb) in seen.into_iter().take(8) {
        chips.push(Chip {
            id: format!("series:{label}").into(),
            active: f.series.as_deref() == Some(label.as_str()),
            tint: Color::from_rgb_u8(rgb.0, rgb.1, rgb.2),
            label: label.into(),
        });
    }
    app.set_filter_chips(ModelRc::from(Rc::new(VecModel::from(chips))));
    app.set_filter_active(view.is_filtered());
}

pub(crate) fn progress_reporter(app: slint::Weak<AppWindow>) -> impl Fn(f64) + Send + 'static {
    move |p: f64| {
        let app = app.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(a) = app.upgrade() {
                a.global::<Prefs>().set_spice_downloading(true);
                a.global::<Prefs>().set_spice_progress(p as f32);
            }
        });
    }
}

thread_local! {
    /// Toasts waiting for the one on screen to finish.
    static TOASTS: std::cell::RefCell<std::collections::VecDeque<(SharedString, ToastKind)>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

/// At most this many wait; past it the oldest waiting one is dropped.
const TOAST_QUEUE_MAX: usize = 6;

/// The gap between one toast fading out and the next coming in.
const TOAST_GAP: std::time::Duration = std::time::Duration::from_millis(250);

/// Show a toast in the bottom-right corner, or queue it behind the one
/// showing. A repeat of the one showing or already waiting is dropped.
pub(crate) fn toast(app: &AppWindow, kind: ToastKind, msg: impl Into<SharedString>) {
    let msg = msg.into();
    let t = app.global::<Toast>();
    let showing = t.get_shown();
    let queued = TOASTS.with(|q| {
        let mut q = q.borrow_mut();
        if (showing && t.get_msg() == msg && t.get_kind() == kind)
            || q.iter().any(|(m, k)| *m == msg && *k == kind)
        {
            return true;
        }
        if !showing && q.is_empty() {
            return false;
        }
        if q.len() >= TOAST_QUEUE_MAX {
            q.pop_front();
        }
        q.push_back((msg.clone(), kind));
        true
    });
    if !queued {
        show_toast(app, msg, kind);
    }
}

fn show_toast(app: &AppWindow, msg: SharedString, kind: ToastKind) {
    if kind == ToastKind::Error {
        crate::sound::play(crate::sound::Cue::Error);
    }
    let t = app.global::<Toast>();
    t.set_ticks(toast_ticks(msg.chars().count(), kind));
    t.set_msg(msg);
    t.set_kind(kind);
}

/// The one on screen is done (`Toast.next`): bring on the next after a gap.
pub(crate) fn next_toast(app: &AppWindow) {
    if TOASTS.with(|q| q.borrow().is_empty()) {
        return;
    }
    let app_weak = app.as_weak();
    slint::Timer::single_shot(TOAST_GAP, move || {
        let Some(app) = app_weak.upgrade() else {
            return;
        };
        if app.global::<Toast>().get_shown() {
            return;
        }
        if let Some((msg, kind)) = TOASTS.with(|q| q.borrow_mut().pop_front()) {
            show_toast(&app, msg, kind);
        }
    });
}

/// How long a toast stays up, in the 100 ms ticks the UI counts down: long
/// enough to read (about 15 characters a second, after a moment to notice
/// it), and longer for errors, which say something went wrong and often why.
fn toast_ticks(chars: usize, kind: ToastKind) -> i32 {
    let (floor, cap) = match kind {
        ToastKind::Error => (5.0, 15.0),
        _ => (2.6, 10.0),
    };
    let read = 1.2 + chars as f64 / 15.0;
    (read.clamp(floor, cap) * 10.0).round() as i32
}

pub(crate) fn finish_save(app: Option<&AppWindow>, label: &str, result: Result<(), String>) {
    if let Err(ref e) = result {
        config::report_save(label, Err(e.clone()));
    }
    if let (Some(app), Err(e)) = (app, result) {
        toast(app, ToastKind::Error, format!("Couldn't save {label}: {e}"));
    }
}

/// Open a folder in the file manager, or a file in its default app.
pub(crate) fn open_path(path: &Path) {
    crate::platform::open_path(path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toast_time_grows_with_length_and_errors_stay_longer() {
        // Short notes keep the old 2.6 s.
        assert_eq!(toast_ticks(12, ToastKind::Success), 26);
        assert_eq!(toast_ticks(12, ToastKind::Info), 26);
        // A long one gets time to be read, up to a cap.
        assert_eq!(toast_ticks(90, ToastKind::Info), 72);
        assert_eq!(toast_ticks(1000, ToastKind::Info), 100);
        // Errors: never under 5 s, and longer at any length.
        assert_eq!(toast_ticks(12, ToastKind::Error), 50);
        assert!(toast_ticks(150, ToastKind::Error) > toast_ticks(150, ToastKind::Info));
        assert_eq!(toast_ticks(1000, ToastKind::Error), 150);
    }
}
