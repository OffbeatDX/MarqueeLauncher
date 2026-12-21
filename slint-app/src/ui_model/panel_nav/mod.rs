//! Controller/keyboard navigation inside the slide-in panels and dialogs.
//!
//! Settings and the two editors each have a function that lists the slots
//! currently on screen, in the order they appear, built from a small snapshot
//! of what is shown (so the layouts are unit-tested here). Moving focus steps
//! through that list; accept acts on the focused slot. The Slint side only
//! compares its controls against `Nav.*` to draw the ring (which scrolls itself
//! into view, see FocusRing), and — for controls Rust can't reach (text fields
//! to focus, the dialogs' `if`-built contents) — runs the action when Rust
//! bumps the matching `*-accept` counter.
//!
//! ↑/↓ move between controls. ←/→ change the focused control's value: a
//! select steps, a checkbox flips, a volume slider moves in 5% steps
//! (stopping at 100%). A pad with no ↑/↓ bound walks the list with ←/→
//! instead, as before they existed; its sliders are grabbed with accept, then
//! ←/→ move them until accept or Back lets go.
//!
//! Text fields: accept focuses the field so the user can type (subscreen keypad
//! or a physical keyboard). Selects: accept cycles to the next option. Stats
//! is scroll-only (it's read-only).
//!
//! Controls: a slot per row (see `controls_slots`). Accept on a bind waits for
//! its new input; while it waits, every controller but the one being bound
//! stays live, and Back from one of them (or Escape) cancels the wait, while
//! nothing else acts (see `controls_capture_takes`). A bound row's clear
//! button is the slot after it: ↑/↓ skip it and → reaches it, or a pad
//! without ↑/↓ walks onto it with ←/→.

use super::toast;
use crate::{
    AppWindow, GameEdit, GameEditorSlot, Nav, Platform, ScanState, ServerEditorSlot, Servers,
    SettingsSlot, Spice2tuxState, SteamState, ToastKind,
};
#[cfg(test)]
use crate::{ControlsSlot, GameKind};
use slint::{ComponentHandle, Model};

/// PinPad slots (1-9, Back, 0, Enter, Cancel) — see pinpad.slint.
const PIN_SLOTS: i32 = 13;

/// Volume step while a slider is grabbed, in percent.
const VOLUME_STEP: i32 = 5;

/// The panel or dialog that has the input. Priority mirrors the Back-button
/// chain: the top-most overlay.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Top {
    Migration,
    Pin,
    Scan,
    Steam,
    Spice2tux,
    GameEditor,
    ServerEditor,
    Stats,
    Controls,
    Settings,
}

fn top(app: &AppWindow) -> Option<Top> {
    Some(if app.get_migration_offer() {
        Top::Migration
    } else if app.get_pin_open() {
        Top::Pin
    } else if app.get_scan_open() {
        Top::Scan
    } else if app.get_steam_import_open() {
        Top::Steam
    } else if app.get_spice2tux_import_open() {
        Top::Spice2tux
    } else if app.get_game_editor_open() {
        Top::GameEditor
    } else if app.get_server_editor_open() {
        Top::ServerEditor
    } else if app.get_stats_open() {
        Top::Stats
    } else if app.get_controls_open() {
        Top::Controls
    } else if app.get_settings_open() {
        Top::Settings
    } else {
        return None;
    })
}

/// One control back or forward in the list (`delta` places, clamped).
pub(crate) fn nav(app: &AppWindow, delta: i32) {
    let nav = app.global::<Nav>();
    match top(app) {
        None => {}
        Some(Top::Migration) => {
            app.set_migration_focus(super::migration_focus_step(
                app.get_migration_focus(),
                delta,
            ));
        }
        Some(Top::Pin) => nav.set_pin(move_slot(nav.get_pin(), delta, PIN_SLOTS, |_| true)),
        Some(Top::Scan) => {
            let rows = app.global::<ScanState>().get_rows();
            nav.set_scan(move_list_slot(
                nav.get_scan(),
                delta,
                rows.row_count(),
                |i| rows.row_data(i).is_some_and(|r| !r.already),
            ));
        }
        Some(Top::Steam) => {
            let rows = app.global::<SteamState>().get_rows();
            nav.set_steam(move_list_slot(
                nav.get_steam(),
                delta,
                rows.row_count(),
                |i| rows.row_data(i).is_some_and(|r| !r.already),
            ));
        }
        Some(Top::Spice2tux) => {
            let rows = app.global::<Spice2tuxState>().get_rows();
            nav.set_spice2tux(move_list_slot(
                nav.get_spice2tux(),
                delta,
                rows.row_count(),
                |i| rows.row_data(i).is_some_and(|r| !r.already),
            ));
        }
        Some(Top::GameEditor) => {
            let ge = app.global::<GameEdit>();
            let platform = app.global::<Platform>();
            let slots = game_editor_slots_for(
                ge.get_kind(),
                ge.get_is_new(),
                platform.get_has_rotation(),
                platform.get_has_subscreen() && platform.get_has_touch_routing(),
                platform.get_has_spice_updater(),
                platform.get_linux() && platform.get_has_spice2tux(),
            );
            let cur = focused(nav.get_game_editor(), GameEditorSlot::None);
            if let Some(slot) = step(&slots, cur, delta) {
                nav.set_game_editor(slot);
            }
        }
        Some(Top::ServerEditor) => {
            let se = app.global::<Servers>();
            let slots = server_editor_slots(se.get_segatools(), se.get_is_new());
            let cur = focused(nav.get_server_editor(), ServerEditorSlot::None);
            if let Some(slot) = step(&slots, cur, delta) {
                nav.set_server_editor(slot);
            }
        }
        Some(Top::Stats) => app.invoke_stats_nav_scroll(delta),
        Some(Top::Controls) => controls_move(app, delta, false),
        Some(Top::Settings) => {
            let slots = settings_slots(&SettingsLayout::of(app));
            let cur = match nav.get_settings() {
                SettingsSlot::None => None,
                slot => Some((slot, nav.get_settings_row())),
            };
            // A focused slot that has gone lands on its nearest neighbour,
            // not back at the top.
            let next = match cur {
                Some(c) if !slots.contains(&c) => Some(survivor_or(&slots, c, delta))
                    .filter(|s| slots.contains(s))
                    .or_else(|| step(&slots, None, delta)),
                c => step(&slots, c, delta),
            };
            if let Some((slot, row)) = next {
                focus_settings(app, slot, row);
            }
            remember(&slots);
        }
    }
}

/// ↑/↓ from a keyboard or pad that has them bound: move between controls
/// (the PIN pad is a grid, so a row at a time). Moving lets go of a grabbed
/// slider.
pub(crate) fn up_down(app: &AppWindow, delta: i32) {
    release_grab(app);
    match top(app) {
        Some(Top::Pin) => {
            let nav = app.global::<Nav>();
            nav.set_pin(pin_row_step(nav.get_pin(), delta));
        }
        Some(Top::Controls) => controls_move(app, delta, true),
        _ => nav(app, delta),
    }
}

/// ←/→. From a source with ↑/↓ bound, they change the focused control's
/// value: a select steps (stopping at its ends), a toggle flips, a slider
/// moves. Without ↑/↓ they walk the list as they always have, so nobody is
/// stranded; a slider then needs accept to grab it first.
pub(crate) fn left_right(app: &AppWindow, delta: i32, vertical: bool) {
    let nav = app.global::<Nav>();
    if !vertical {
        if top(app) == Some(Top::Settings) && nav.get_settings_grab() {
            nudge_volume(app, delta.signum());
        } else {
            self::nav(app, delta);
        }
        return;
    }
    let dir = delta.signum();
    match top(app) {
        None => {}
        Some(Top::Migration) => self::nav(app, dir),
        // The keypad's rows read left to right.
        Some(Top::Pin) => nav.set_pin(move_slot(nav.get_pin(), dir, PIN_SLOTS, |_| true)),
        // Plain lists: nothing to change, so ←/→ still move.
        Some(Top::Scan | Top::Steam | Top::Spice2tux | Top::Stats) => self::nav(app, dir),
        Some(Top::Controls) => controls_adjust(app, dir),
        Some(Top::GameEditor) => {
            nav.set_adjust_dir(dir);
            nav.set_game_editor_adjust(nav.get_game_editor_adjust() + 1);
        }
        Some(Top::ServerEditor) => {
            nav.set_adjust_dir(dir);
            nav.set_server_editor_adjust(nav.get_server_editor_adjust() + 1);
        }
        Some(Top::Settings) => settings_adjust(app, dir),
    }
}

pub(crate) fn accept(app: &AppWindow, origin: &crate::gamepad::Origin) {
    let nav = app.global::<Nav>();
    match top(app) {
        Some(Top::Migration) => {
            if app.get_migration_focus() == 1 {
                app.invoke_migrate_legacy();
            } else {
                app.invoke_dismiss_migration();
            }
        }
        Some(Top::Pin) => nav.set_pin_accept(nav.get_pin_accept() + 1),
        Some(Top::Scan) => nav.set_scan_accept(nav.get_scan_accept() + 1),
        Some(Top::Steam) => nav.set_steam_accept(nav.get_steam_accept() + 1),
        Some(Top::Spice2tux) => nav.set_spice2tux_accept(nav.get_spice2tux_accept() + 1),
        Some(Top::GameEditor) => nav.set_game_editor_accept(nav.get_game_editor_accept() + 1),
        Some(Top::ServerEditor) => nav.set_server_editor_accept(nav.get_server_editor_accept() + 1),
        Some(Top::Settings) => settings_accept(app, origin.vertical),
        Some(Top::Controls) => controls_accept(app, origin.pad.as_deref().unwrap_or("")),
        Some(Top::Stats) | None => {}
    }
}

/// Back while a volume slider is grabbed lets go of it, and on a select with
/// a pending value drops the value, rather than closing Settings. True when
/// it did either.
pub(crate) fn back_release(app: &AppWindow) -> bool {
    // A dialog opened from Settings owns Back, even with a pending select behind it.
    if top(app) != Some(Top::Settings) {
        return false;
    }
    let nav = app.global::<Nav>();
    if nav.get_settings_pending() >= 0 {
        nav.set_settings_pending(-1);
        return true;
    }
    release_grab(app)
}

fn release_grab(app: &AppWindow) -> bool {
    let nav = app.global::<Nav>();
    let grabbed = app.get_settings_open() && nav.get_settings_grab();
    if grabbed {
        nav.set_settings_grab(false);
    }
    grabbed
}

/// ↑/↓ on the PIN pad: keys 1-9 and Back/0/Enter in rows of three, Cancel
/// alone below them. Entering with no focus lands on the near end.
fn pin_row_step(cur: i32, delta: i32) -> i32 {
    const CANCEL: i32 = PIN_SLOTS - 1;
    let d = delta.signum();
    if !(0..PIN_SLOTS).contains(&cur) {
        return if d < 0 { CANCEL } else { 0 };
    }
    if cur == CANCEL {
        // Up from Cancel lands on 0, the middle of the row above.
        return if d < 0 { 10 } else { CANCEL };
    }
    let next = cur + 3 * d;
    if next >= CANCEL {
        CANCEL
    } else if next < 0 {
        cur
    } else {
        next
    }
}

fn focused<T: PartialEq + Copy>(slot: T, none: T) -> Option<T> {
    (slot != none).then_some(slot)
}

/// Step `delta` places through `slots` from `cur`, clamped at the ends. With
/// nothing focused, or with the focused slot no longer shown, the first press
/// lands on the near end.
fn step<T: PartialEq + Clone>(slots: &[T], cur: Option<T>, delta: i32) -> Option<T> {
    let last = slots.len().checked_sub(1)?;
    let at = match cur.and_then(|c| slots.iter().position(|s| *s == c)) {
        Some(i) => (i as i64 + delta as i64).clamp(0, last as i64) as usize,
        None if delta < 0 => last,
        None => 0,
    };
    Some(slots[at].clone())
}

/// One visible-slot step over a numbered layout (the PIN pad), `|delta|`
/// times, clamped at the ends. `-1` (no focus) enters at the near end.
fn move_slot(cur: i32, delta: i32, total: i32, visible: impl Fn(i32) -> bool) -> i32 {
    let step = if delta < 0 { -1 } else { 1 };
    let mut cur = cur;
    let mut reps = delta.abs().max(1);
    if cur < 0 {
        cur = if step > 0 { -1 } else { total };
        reps = 1;
    }
    for _ in 0..reps {
        let mut k = cur + step;
        while (0..total).contains(&k) && !visible(k) {
            k += step;
        }
        if (0..total).contains(&k) {
            cur = k;
        } else {
            break;
        }
    }
    if (0..total).contains(&cur) {
        cur
    } else {
        -1
    }
}

/// The import lists: slot 0 is the header button, then one per
/// row (rows that can't be picked are skipped), then Cancel and Import.
fn move_list_slot(cur: i32, delta: i32, rows: usize, pickable: impl Fn(usize) -> bool) -> i32 {
    let rows = rows as i32;
    move_slot(cur, delta, rows + 3, |k| {
        k == 0 || k > rows || pickable((k - 1) as usize)
    })
}

mod controls;
mod editors;
mod settings;
#[cfg(test)]
mod tests;

pub(crate) use controls::controls_capture_takes;
#[cfg(test)]
#[allow(unused_imports)]
use controls::*;
use controls::{controls_accept, controls_adjust, controls_move, controls_page};
#[cfg(test)]
#[allow(unused_imports)]
use editors::*;
use editors::{game_editor_slots_for, server_editor_slots};
#[cfg(test)]
#[allow(unused_imports)]
use settings::*;
use settings::{
    focus_settings, nudge_volume, remember, settings_accept, settings_adjust, settings_slots,
    survivor_or, SettingsLayout,
};
pub(crate) use settings::{page, settings_layout_changed};

#[cfg(test)]
mod migration_and_pin_tests {
    use super::*;

    #[test]
    fn move_slot_clamps_two_button_dialog_and_pin_pad() {
        assert_eq!(move_slot(-1, 1, 2, |_| true), 0);
        assert_eq!(move_slot(-1, -1, 2, |_| true), 1);
        assert_eq!(move_slot(0, 1, 2, |_| true), 1);
        assert_eq!(move_slot(1, 1, 2, |_| true), 1);
        assert_eq!(move_slot(1, -1, 2, |_| true), 0);
        assert_eq!(move_slot(0, -1, 2, |_| true), 0);

        // PIN pad horizontal stepping enters at ends and clamps across 0..12.
        assert_eq!(move_slot(-1, 1, PIN_SLOTS, |_| true), 0);
        assert_eq!(move_slot(-1, -1, PIN_SLOTS, |_| true), 12);
        assert_eq!(move_slot(11, 1, PIN_SLOTS, |_| true), 12);
        assert_eq!(move_slot(12, 1, PIN_SLOTS, |_| true), 12);
        assert_eq!(move_slot(0, -1, PIN_SLOTS, |_| true), 0);
    }

    #[test]
    fn pin_row_step_handles_out_of_range_and_middle_rows() {
        assert_eq!(pin_row_step(99, 1), 0);
        assert_eq!(pin_row_step(99, -1), 12);
        assert_eq!(pin_row_step(0, 1), 3);
        assert_eq!(pin_row_step(3, 1), 6);
        assert_eq!(pin_row_step(6, 1), 9);
        assert_eq!(pin_row_step(10, -1), 7);
        assert_eq!(pin_row_step(11, -1), 8);
    }
}
