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
        || app.get_spice2tux_import_open()
        || app.get_pin_open()
        || app.get_migration_offer()
}

pub(crate) fn attract_blocked(app: &AppWindow) -> bool {
    app.get_running()
        || app.get_preparing()
        || app.global::<Prefs>().get_spice_updating()
        || overlay_open(app)
        || app.global::<Recap>().get_shown()
        || app.global::<Selection>().get_confirm_open()
        || app.global::<QuickBind>().get_open()
}

/// Run one keyboard or controller action. `origin` says where it came from:
/// whether it has ↑/↓ bound decides what ←/→ do in panels.
pub(crate) fn apply_action(app: &AppWindow, action: gamepad::Action, origin: &gamepad::Origin) {
    if app.get_preparing() {
        if matches!(action, gamepad::Action::Back | gamepad::Action::Launch) {
            app.invoke_stop();
        }
        return;
    }
    if matches!(action, gamepad::Action::Back)
        && !app.get_pin_open()
        && !app.get_waiting_label().is_empty()
    {
        app.invoke_stop();
        return;
    }
    if app.get_running() && !app.get_pin_open() {
        return;
    }
    let spice = app.global::<Prefs>();
    if spice.get_spice_updating() {
        use gamepad::Action::*;
        if !spice.get_spice_installing() {
            match action {
                Back => spice.invoke_cancel_spice(false),
                NavLeft | NavUp => spice.set_spice_launch_focus(false),
                NavRight | NavDown => spice.set_spice_launch_focus(spice.get_spice_prelaunch()),
                Launch => spice.invoke_cancel_spice(spice.get_spice_launch_focus()),
                _ => {}
            }
        }
        return;
    }
    // The press that ends attract mode only brings the library back.
    if crate::attract::intercept(app) {
        return;
    }
    use gamepad::Action::*;
    // A native popup may have its own window, so dispatch directly to its
    // shared selection instead of sending synthetic keys to the parent.
    let nav = app.global::<crate::Nav>();
    let count = nav.get_popup_count();
    if count > 0 {
        if nav.get_popup_result() == 0 {
            let delta = match action {
                NavLeft | NavUp => -1,
                NavRight | NavDown => 1,
                PageLeft => -5,
                PageRight => 5,
                Launch => return nav.set_popup_result(1),
                Back => return nav.set_popup_result(-1),
                _ => return,
            };
            nav.set_popup_index((nav.get_popup_index() + delta).clamp(0, count - 1));
        }
        return;
    }
    // The legacy migration dialog sits above everything else: ←/→ (or ↑/↓)
    // pick "Not now" or "Import", Launch activates the focused button, Back
    // dismisses. Nothing reaches the library or panels behind it.
    if app.get_migration_offer() {
        match action {
            Back => app.invoke_dismiss_migration(),
            NavLeft | NavUp | NavRight | NavDown => {
                let dir = if matches!(action, NavLeft | NavUp) {
                    -1
                } else {
                    1
                };
                let cur = app.get_migration_focus();
                let next = migration_focus_step(cur, dir);
                if next != cur {
                    app.set_migration_focus(next);
                    crate::sound::tick();
                }
            }
            Launch => {
                if app.get_migration_focus() == 1 {
                    app.invoke_migrate_legacy();
                } else {
                    app.invoke_dismiss_migration();
                }
            }
            _ => {}
        }
        return;
    }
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
    // Recap owns input. A stray accept closes it without launching a game.
    let recap = app.global::<Recap>();
    if app.get_recap_visible() {
        match action {
            NavLeft | NavUp | PageLeft => recap.invoke_choose(false),
            NavRight | NavDown | PageRight => recap.invoke_choose(true),
            Launch if recap.get_play_focused() => recap.invoke_play_again(),
            Back | Launch => recap.set_shown(false),
            _ => {}
        }
        return;
    }
    let overlay = overlay_open(app);
    let slots = app.get_filter_slots();
    let focus = app.get_filter_focus();
    if slots > 0 {
        let edge = app.get_focused_index() == 0;
        if let Some(next) = filter_step(action, focus, slots, edge, origin.vertical) {
            if next != focus {
                app.set_filter_focus(next);
                crate::sound::tick();
            }
            return;
        }
        if focus >= 0 {
            match action {
                Launch => return app.invoke_activate_filter(),
                Settings | Controls | Stats | Search | Fullscreen => {}
                _ => return,
            }
        }
    }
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
            } else if app.get_migration_offer() {
                app.invoke_dismiss_migration();
            } else if app.get_pin_open() {
                app.set_pin_open(false);
            } else if app.get_scan_open() {
                app.set_scan_open(false);
            } else if app.get_steam_import_open() {
                app.set_steam_import_open(false);
            } else if app.get_spice2tux_import_open() {
                app.set_spice2tux_import_open(false);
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
            } else if app.get_search_focused() {
                app.set_search_text(Default::default());
                app.invoke_unfocus_search();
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
            if !overlay && !wizard {
                app.invoke_focus_search();
            }
        }
    }
}

/// -1 is the carousel. A controller without vertical binds reaches Sort by
/// stepping left from the first game, and returns by stepping right past it.
fn filter_step(
    action: gamepad::Action,
    focus: i32,
    slots: i32,
    edge: bool,
    vertical: bool,
) -> Option<i32> {
    use gamepad::Action::*;
    if slots <= 0 {
        return None;
    }
    let last = slots - 1;
    if focus < 0 {
        return match action {
            NavUp => Some(0),
            NavLeft if edge && !vertical => Some(last),
            _ => None,
        };
    }
    match action {
        NavDown | Back => Some(-1),
        NavUp => Some(focus),
        PageLeft => Some(0),
        PageRight => Some(last),
        NavLeft => Some((focus - 1).max(0)),
        NavRight if !vertical && focus >= last => Some(-1),
        NavRight => Some((focus + 1).min(last)),
        _ => None,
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

/// Move focus between the two migration dialog buttons (0 = Not now, 1 = Import).
pub(crate) fn migration_focus_step(cur: i32, delta: i32) -> i32 {
    if delta < 0 {
        0
    } else if delta > 0 {
        1
    } else {
        cur.clamp(0, 1)
    }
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
        (
            nav.get_scan(),
            nav.get_steam(),
            nav.get_spice2tux(),
            nav.get_pin(),
            app.get_migration_focus(),
        ),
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
/// the welcome hub. Library filter navigation is handled in apply_action.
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
    prefs.set_launcher_updates(s.launcher_updates);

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
    // The hotkey row reflects registration. Refreshing library data here
    // must not turn a rejected startup binding back into a working one.

    refresh_kb_models_only(app, cfg);
    refresh_pad_models_only(app, cfg);
    refresh_hints(app, cfg);
    rebuild_chips(app, view, cfg);
    apply_audio(app, &asio.get());
    crate::wiring::sounds::apply(app, s);
}

pub(crate) mod audio;
use audio::apply_audio;

/// What this build can do, and the copy that differs by OS (`Platform` in
/// stores.slint, whose defaults are the Windows values).
fn apply_platform(app: &AppWindow) {
    use crate::platform as p;
    let g = app.global::<crate::Platform>();
    g.set_has_asio(p::HAS_ASIO);
    g.set_has_arcade(p::HAS_ARCADE);
    g.set_has_spice_updater(p::HAS_SPICE_UPDATER);
    g.set_has_spice2tux(crate::spice2tux::available());
    g.set_linux(cfg!(target_os = "linux"));
    g.set_has_subscreen(p::HAS_SUBSCREEN);
    g.set_has_touch_routing(p::HAS_TOUCH_ROUTING);
    g.set_has_rotation(p::has_rotation());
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

type SpiceJob = std::sync::Arc<crate::updater::SpiceUpdate>;

thread_local! {
    static ACTIVE_SPICE: std::cell::RefCell<Option<SpiceJob>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn start_spice_update(app: &AppWindow, prelaunch: bool) -> SpiceJob {
    let job = SpiceJob::default();
    ACTIVE_SPICE.with(|active| active.replace(Some(job.clone())));
    let prefs = app.global::<Prefs>();
    prefs.set_spice_prelaunch(prelaunch);
    prefs.set_spice_launch_focus(false);
    prefs.set_spice_installing(false);
    prefs.set_spice_downloading(false);
    prefs.set_spice_progress(0.0);
    prefs.set_spice_updating(true);
    job
}

fn current_spice_job(job: &SpiceJob) -> bool {
    ACTIVE_SPICE.with(|active| {
        active
            .borrow()
            .as_ref()
            .is_some_and(|j| SpiceJob::ptr_eq(j, job))
    })
}

pub(crate) fn finish_spice_update(app: &AppWindow, job: &SpiceJob) -> bool {
    if !current_spice_job(job) {
        return false;
    }
    ACTIVE_SPICE.with(|active| active.take());
    let prefs = app.global::<Prefs>();
    prefs.set_spice_updating(false);
    prefs.set_spice_downloading(false);
    prefs.set_spice_progress(0.0);
    true
}

pub(crate) fn abandon_spice_update() {
    if let Some(job) = ACTIVE_SPICE.with(|active| active.take()) {
        job.cancel();
    }
}

pub(crate) fn cancel_spice_update(app: &AppWindow) -> bool {
    let job = ACTIVE_SPICE.with(|active| active.borrow().clone());
    job.is_some_and(|job| job.cancel() && finish_spice_update(app, &job))
}

pub(crate) fn progress_reporter(
    app: slint::Weak<AppWindow>,
    job: SpiceJob,
) -> impl Fn(crate::updater::SpiceProgress) + Send + 'static {
    use crate::updater::SpiceProgress;
    let last = std::cell::Cell::new(None);
    move |event| {
        if let SpiceProgress::Downloading(p) = event {
            let percent = Some(p as u32);
            if last.replace(percent) == percent {
                return;
            }
        }
        let app = app.clone();
        let job = job.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if !current_spice_job(&job) {
                return;
            }
            let Some(app) = app.upgrade() else { return };
            let prefs = app.global::<Prefs>();
            match event {
                SpiceProgress::Downloading(p) => {
                    prefs.set_spice_downloading(true);
                    prefs.set_spice_progress(p as f32);
                }
                SpiceProgress::Installing => prefs.set_spice_installing(true),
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
pub(crate) fn toast_idle(app: &AppWindow) -> bool {
    !app.global::<Toast>().get_shown() && TOASTS.with(|q| q.borrow().is_empty())
}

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
    fn popup_owns_pad_navigation_accept_and_back() {
        use gamepad::Action::*;
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let nav = app.global::<crate::Nav>();
        let pad = gamepad::Origin {
            pad: Some("test".into()),
            vertical: true,
        };
        app.set_settings_open(true);
        nav.set_popup_count(4);
        apply_action(&app, NavDown, &pad);
        assert_eq!(nav.get_popup_index(), 1);
        apply_action(&app, PageRight, &pad);
        assert_eq!(nav.get_popup_index(), 3);
        apply_action(&app, NavLeft, &pad);
        assert_eq!(nav.get_popup_index(), 2);
        apply_action(&app, Settings, &pad);
        apply_action(&app, Back, &pad);
        assert!(app.get_settings_open());
        assert_eq!(nav.get_popup_result(), -1);
        nav.set_popup_result(0);
        apply_action(&app, Launch, &pad);
        assert_eq!(nav.get_popup_result(), 1);
    }

    #[test]
    fn wizard_keeps_tab_and_search_and_back_blurs_library_search() {
        use slint::platform::{Key, WindowEvent};
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let pad = gamepad::Origin {
            pad: Some("test".into()),
            vertical: true,
        };
        app.set_first_run(true);
        app.set_warming(false);
        let leaked = Rc::new(std::cell::Cell::new(false));
        let seen = leaked.clone();
        app.on_key_combo(move |_, _, _, _| {
            seen.set(true);
            false
        });
        let press = |text: SharedString| {
            app.window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            app.window()
                .dispatch_event(WindowEvent::KeyReleased { text });
        };
        press(Key::Backtab.into());
        assert_eq!(app.get_wizard_focus(), app.get_wizard_slots() - 1);
        press(Key::Tab.into());
        assert_eq!(app.get_wizard_focus(), 0);
        press("/".into());
        assert!(!leaked.get());
        apply_action(&app, gamepad::Action::Search, &pad);
        app.invoke_focus_search();
        assert!(!app.get_search_focused());
        app.set_onboarding_done(true);
        apply_action(&app, gamepad::Action::Search, &pad);
        assert!(app.get_search_focused());
        app.set_search_text("test".into());
        apply_action(&app, gamepad::Action::Back, &pad);
        assert!(!app.get_search_focused());
        assert!(app.get_search_text().is_empty());
    }

    #[test]
    fn cancelled_spice_worker_cannot_finish_a_new_job() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        let prefs = app.global::<Prefs>();
        let old = start_spice_update(&app, true);
        let choice = Rc::new(std::cell::Cell::new(None));
        let result = choice.clone();
        prefs.on_cancel_spice(move |launch| result.set(Some(launch)));
        let origin = gamepad::Origin::keyboard(true);
        apply_action(&app, gamepad::Action::NavRight, &origin);
        apply_action(&app, gamepad::Action::Launch, &origin);
        assert_eq!(choice.take(), Some(true));
        assert!(cancel_spice_update(&app));
        let manual = start_spice_update(&app, false);
        assert!(!current_spice_job(&old));
        assert!(!finish_spice_update(&app, &old));
        assert!(prefs.get_spice_updating());
        apply_action(&app, gamepad::Action::NavRight, &origin);
        apply_action(&app, gamepad::Action::Launch, &origin);
        assert_eq!(choice.take(), Some(false));
        prefs.set_spice_installing(true);
        apply_action(&app, gamepad::Action::Back, &origin);
        assert_eq!(choice.take(), None);
        assert!(finish_spice_update(&app, &manual));
        assert!(!prefs.get_spice_updating());
    }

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

    #[test]
    fn filter_navigation_keeps_sort_reachable_with_or_without_vertical_binds() {
        use gamepad::Action::*;
        assert_eq!(filter_step(NavUp, -1, 0, true, true), None);
        assert_eq!(filter_step(NavUp, -1, 1, false, true), Some(0));
        assert_eq!(filter_step(PageRight, 0, 40, false, true), Some(39));
        assert_eq!(filter_step(NavRight, 39, 40, false, true), Some(39));
        assert_eq!(filter_step(NavDown, 39, 40, false, true), Some(-1));
        assert_eq!(filter_step(Back, 0, 40, false, true), Some(-1));
        assert_eq!(filter_step(NavLeft, -1, 3, false, false), None);
        assert_eq!(filter_step(NavLeft, -1, 3, true, false), Some(2));
        assert_eq!(filter_step(NavLeft, 2, 3, true, false), Some(1));
        assert_eq!(filter_step(NavRight, 2, 3, true, false), Some(-1));
    }

    #[test]
    fn migration_focus_steps_between_dismiss_and_import() {
        assert_eq!(migration_focus_step(1, -1), 0);
        assert_eq!(migration_focus_step(0, -1), 0);
        assert_eq!(migration_focus_step(0, 1), 1);
        assert_eq!(migration_focus_step(1, 1), 1);
        assert_eq!(migration_focus_step(-1, 0), 0);
        assert_eq!(migration_focus_step(5, 0), 1);
    }
}
