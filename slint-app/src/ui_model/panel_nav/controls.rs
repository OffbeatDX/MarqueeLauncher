use super::*;
use crate::{AppWindow, BindRow, Controls, ControlsSlot, Nav};
use slint::{ComponentHandle, Model, ModelRc, SharedString};

// ---- Controls ------------------------------------------------------------

/// A Controls slot: its kind, the controller's index in
/// `Controls.pad-profiles` (-1 for none) and the bind row's action ("" for
/// none). Mirrors `Nav.controls`, `Nav.controls-pad`, `Nav.controls-action`.
pub(crate) type ControlsFocus = (ControlsSlot, i32, SharedString);

/// One bind row: its action, and whether it's bound (only then is its clear
/// button a slot).
pub(crate) type RowLayout = (SharedString, bool);

/// What the Controls panel is showing, as far as focus is concerned.
#[derive(Clone, Default)]
pub(crate) struct ControlsLayout {
    pub kb_expanded: bool,
    /// The keyboard's bind rows, top to bottom.
    pub kb_rows: Vec<RowLayout>,
    /// The force-stop hotkey row (shown when elevated), and whether it's set.
    pub force_stop: Option<bool>,
    pub pads: Vec<PadLayout>,
}

#[derive(Clone, Default)]
pub(crate) struct PadLayout {
    pub expanded: bool,
    pub rows: Vec<RowLayout>,
}

impl ControlsLayout {
    fn of(app: &AppWindow) -> Self {
        let c = app.global::<Controls>();
        let rows = |models: [ModelRc<BindRow>; 3]| -> Vec<RowLayout> {
            models
                .iter()
                .flat_map(|m| m.iter())
                .map(|r| (r.action, r.bound))
                .collect()
        };
        let expanded = c.get_expanded_pad_id();
        Self {
            kb_expanded: c.get_kb_expanded(),
            kb_rows: rows([c.get_kb_nav(), c.get_kb_game(), c.get_kb_app()]),
            force_stop: c
                .get_elevated()
                .then(|| c.get_force_stop_hotkey() != "Disabled"),
            pads: c
                .get_pad_profiles()
                .iter()
                .map(|p| PadLayout {
                    expanded: !expanded.is_empty() && p.id == expanded,
                    rows: rows([p.nav, p.game, p.app]),
                })
                .collect(),
        }
    }
}

/// The Controls slots on screen, top to bottom. Matches controls-panel.slint:
/// the KEYBOARD header, its rows when open (each bind, then its clear button
/// when bound) and the force-stop hotkey; Add controller; then per
/// controller its header, rename and remove, and when open the turntable
/// toggle and its rows.
pub(crate) fn controls_slots(l: &ControlsLayout) -> Vec<ControlsFocus> {
    use ControlsSlot::*;
    fn rows(
        out: &mut Vec<ControlsFocus>,
        pad: i32,
        (bind, clear): (ControlsSlot, ControlsSlot),
        rows: &[RowLayout],
    ) {
        for (action, bound) in rows {
            out.push((bind, pad, action.clone()));
            if *bound {
                out.push((clear, pad, action.clone()));
            }
        }
    }
    let at = |slot, pad| (slot, pad, SharedString::new());
    let mut out = vec![at(KbSection, -1)];
    if l.kb_expanded {
        rows(&mut out, -1, (KbBind, KbClear), &l.kb_rows);
        if let Some(bound) = l.force_stop {
            out.push(at(ForceStop, -1));
            if bound {
                out.push(at(ForceStopClear, -1));
            }
        }
    }
    out.push(at(AddPad, -1));
    for (i, p) in l.pads.iter().enumerate() {
        let i = i as i32;
        out.extend([at(PadHeader, i), at(PadRename, i), at(PadRemove, i)]);
        if p.expanded {
            out.push(at(PadRelative, i));
            rows(&mut out, i, (PadBind, PadClear), &p.rows);
        }
    }
    out
}

fn is_clear(slot: ControlsSlot) -> bool {
    use ControlsSlot::*;
    matches!(slot, KbClear | ForceStopClear | PadClear)
}

/// The bind a clear button belongs to; anything else is itself.
fn row_of(f: &ControlsFocus) -> ControlsFocus {
    use ControlsSlot::*;
    let kind = match f.0 {
        KbClear => KbBind,
        ForceStopClear => ForceStop,
        PadClear => PadBind,
        k => k,
    };
    (kind, f.1, f.2.clone())
}

/// The clear button of a bind row, if `f` is one.
fn clear_of(f: &ControlsFocus) -> Option<ControlsFocus> {
    use ControlsSlot::*;
    let kind = match f.0 {
        KbBind => KbClear,
        ForceStop => ForceStopClear,
        PadBind => PadClear,
        _ => return Option::None,
    };
    Some((kind, f.1, f.2.clone()))
}

/// Where the focus belongs when its slot may have gone: itself while shown;
/// a clear button whose row was cleared goes to the row's bind; a row in a
/// section that closed goes to the section's header. `None` when there's no
/// such place (its controller was removed).
pub(super) fn controls_home(slots: &[ControlsFocus], cur: ControlsFocus) -> Option<ControlsFocus> {
    use ControlsSlot::*;
    if slots.contains(&cur) {
        return Some(cur);
    }
    let row = row_of(&cur);
    if slots.contains(&row) {
        return Some(row);
    }
    let header = match cur.0 {
        KbBind | KbClear | ForceStop | ForceStopClear => (KbSection, -1, SharedString::new()),
        PadRelative | PadBind | PadClear => (PadHeader, cur.1, SharedString::new()),
        _ => return Option::None,
    };
    slots.contains(&header).then_some(header)
}

/// One step through the Controls slots: by row with ↑/↓ (`rows_only`: clear
/// buttons are reached with → from their bind, so they're skipped, and from
/// one the step counts from its row), or through every slot for a pad that
/// walks with ←/→.
pub(super) fn controls_step(
    slots: &[ControlsFocus],
    cur: Option<ControlsFocus>,
    delta: i32,
    rows_only: bool,
) -> Option<ControlsFocus> {
    let cur = cur.and_then(|c| controls_home(slots, c));
    if !rows_only {
        return step(slots, cur, delta);
    }
    let rows: Vec<ControlsFocus> = slots.iter().filter(|s| !is_clear(s.0)).cloned().collect();
    step(&rows, cur.map(|c| row_of(&c)), delta)
}

/// What ←/→ do on a Controls slot from a source with ↑/↓.
#[derive(Debug, PartialEq)]
pub(super) enum ControlsAdjust {
    /// → from a bind to its clear button, ← back.
    Focus(ControlsFocus),
    /// → opens a section header, ← closes it.
    Expand(bool),
    /// The turntable toggle flips.
    Flip,
    Nothing,
}

pub(super) fn controls_adjust_of(
    slots: &[ControlsFocus],
    cur: &ControlsFocus,
    dir: i32,
) -> ControlsAdjust {
    use ControlsSlot::*;
    match cur.0 {
        KbSection | PadHeader => ControlsAdjust::Expand(dir > 0),
        PadRelative => ControlsAdjust::Flip,
        k if is_clear(k) && dir < 0 => ControlsAdjust::Focus(row_of(cur)),
        _ if dir > 0 => clear_of(cur)
            .filter(|c| slots.contains(c))
            .map_or(ControlsAdjust::Nothing, ControlsAdjust::Focus),
        _ => ControlsAdjust::Nothing,
    }
}

/// Page-left/right in Controls: to the previous or next header (KEYBOARD,
/// Add controller, each controller). Back from inside a section lands on its
/// own header first. With no focus, forward enters at the top and back at
/// the last header.
pub(super) fn controls_page_of(
    slots: &[ControlsFocus],
    cur: Option<ControlsFocus>,
    delta: i32,
) -> Option<ControlsFocus> {
    use ControlsSlot::*;
    let head = |s: &ControlsFocus| matches!(s.0, KbSection | AddPad | PadHeader);
    let at = cur
        .and_then(|c| controls_home(slots, c))
        .and_then(|c| slots.iter().position(|s| *s == c));
    let Some(at) = at else {
        return if delta < 0 {
            slots.iter().rev().find(|s| head(s)).cloned()
        } else {
            slots.first().cloned()
        };
    };
    if delta > 0 {
        slots[at + 1..]
            .iter()
            .find(|s| head(s))
            .or(Some(&slots[at]))
            .cloned()
    } else {
        slots[..at]
            .iter()
            .rev()
            .find(|s| head(s))
            .or(Some(&slots[at]))
            .cloned()
    }
}

fn controls_focus(app: &AppWindow) -> Option<ControlsFocus> {
    let nav = app.global::<Nav>();
    let slot = nav.get_controls();
    (slot != ControlsSlot::None).then(|| (slot, nav.get_controls_pad(), nav.get_controls_action()))
}

fn set_controls_focus(app: &AppWindow, f: ControlsFocus) {
    let nav = app.global::<Nav>();
    nav.set_controls(f.0);
    nav.set_controls_pad(f.1);
    nav.set_controls_action(f.2);
}

/// Moving lets go of an armed remove button.
pub(super) fn controls_move(app: &AppWindow, delta: i32, rows_only: bool) {
    app.global::<Nav>().set_controls_armed(false);
    let slots = controls_slots(&ControlsLayout::of(app));
    if let Some(f) = controls_step(&slots, controls_focus(app), delta, rows_only) {
        set_controls_focus(app, f);
    }
}

pub(super) fn controls_page(app: &AppWindow, delta: i32) {
    app.global::<Nav>().set_controls_armed(false);
    let slots = controls_slots(&ControlsLayout::of(app));
    if let Some(f) = controls_page_of(&slots, controls_focus(app), delta) {
        set_controls_focus(app, f);
    }
}

pub(super) fn controls_adjust(app: &AppWindow, dir: i32) {
    app.global::<Nav>().set_controls_armed(false);
    let slots = controls_slots(&ControlsLayout::of(app));
    let Some(cur) = controls_focus(app).and_then(|c| controls_home(&slots, c)) else {
        // Nothing focused yet: ←/→ enter the list, as ↑/↓ would.
        if let Some(f) = controls_step(&slots, None, dir, true) {
            set_controls_focus(app, f);
        }
        return;
    };
    match controls_adjust_of(&slots, &cur, dir) {
        ControlsAdjust::Focus(f) => set_controls_focus(app, f),
        ControlsAdjust::Expand(open) => expand(app, &cur, open),
        ControlsAdjust::Flip => flip_relative(app, cur.1),
        ControlsAdjust::Nothing => set_controls_focus(app, cur),
    }
}

fn pad_at(app: &AppWindow, i: i32) -> Option<crate::PadProfile> {
    usize::try_from(i)
        .ok()
        .and_then(|i| app.global::<Controls>().get_pad_profiles().row_data(i))
}

/// Open or close the section `header` heads, cancelling a capture inside a
/// section that closes.
fn expand(app: &AppWindow, header: &ControlsFocus, open: bool) {
    let c = app.global::<Controls>();
    match header.0 {
        ControlsSlot::KbSection => {
            if !open && !c.get_capturing_kb().is_empty() {
                c.invoke_cancel_capture();
            }
            c.set_kb_expanded(open);
        }
        ControlsSlot::PadHeader => {
            let Some(p) = pad_at(app, header.1) else {
                return;
            };
            let is_open = c.get_expanded_pad_id() == p.id;
            if open == is_open {
                return;
            }
            if !open && c.get_pad_capturing_id() == p.id {
                c.invoke_cancel_capture();
            }
            c.set_expanded_pad_id(if open { p.id } else { SharedString::new() });
        }
        _ => {}
    }
}

fn flip_relative(app: &AppWindow, pad: i32) {
    if let Some(p) = pad_at(app, pad) {
        app.global::<Controls>()
            .invoke_pad_set_relative(p.id, !p.relative_axis);
    }
}

/// Accept in Controls, from the controller with profile id `origin` ("" for
/// the keyboard). A controller can't remove its own profile (it would have
/// nothing left to navigate with); removing another takes a second press.
pub(super) fn controls_accept(app: &AppWindow, origin: &str) {
    use ControlsSlot::*;
    let nav = app.global::<Nav>();
    let c = app.global::<Controls>();
    let armed = nav.get_controls_armed();
    nav.set_controls_armed(false);
    let slots = controls_slots(&ControlsLayout::of(app));
    let Some(cur) = controls_focus(app).and_then(|f| controls_home(&slots, f)) else {
        return;
    };
    set_controls_focus(app, cur.clone());
    let pad = pad_at(app, cur.1);
    let origin_s = SharedString::from(origin);
    match cur.0 {
        ControlsSlot::None => {}
        KbSection => expand(app, &cur, !c.get_kb_expanded()),
        KbBind => app.invoke_controls_start_kb_capture(cur.2.clone()),
        ForceStop => app.invoke_controls_start_kb_capture(FORCE_STOP.into()),
        KbClear => {
            c.invoke_clear_kb(cur.2.clone());
            set_controls_focus(app, row_of(&cur));
        }
        ForceStopClear => {
            c.invoke_clear_kb(FORCE_STOP.into());
            set_controls_focus(app, row_of(&cur));
        }
        AddPad => c.invoke_pad_add(),
        PadHeader => {
            let open = pad.is_some_and(|p| c.get_expanded_pad_id() == p.id);
            expand(app, &cur, !open);
        }
        PadRename => nav.set_controls_accept(nav.get_controls_accept() + 1),
        PadRemove => {
            let Some(p) = pad else {
                return;
            };
            if !origin.is_empty() && p.id == origin {
                toast(
                    app,
                    ToastKind::Error,
                    "Can't remove active controller — use another controller, keyboard, or mouse",
                );
            } else if armed {
                c.invoke_pad_remove(p.id, origin_s);
                set_controls_focus(app, (AddPad, -1, SharedString::new()));
            } else {
                nav.set_controls_armed(true);
                toast(
                    app,
                    ToastKind::Info,
                    format!("Press again to remove {}", p.name),
                );
            }
        }
        PadRelative => flip_relative(app, cur.1),
        PadBind => {
            if let Some(p) = pad {
                c.invoke_pad_capture(p.id, cur.2.clone(), origin_s);
            }
        }
        PadClear => {
            if let Some(p) = pad {
                c.invoke_pad_clear(p.id, cur.2.clone(), origin_s);
            }
            set_controls_focus(app, row_of(&cur));
        }
    }
}

/// The keyboard action id of the force-stop hotkey row (wiring/controls.rs).
const FORCE_STOP: &str = "__force_stop";

/// While the Controls panel waits for a bind's new input, the controller
/// being bound is the capture's (the input thread doesn't navigate with it),
/// and the others, which do reach here, can only cancel the wait: Back
/// cancels it and nothing else acts, so no press does two things at once.
/// True when it took the action.
pub(crate) fn controls_capture_takes(app: &AppWindow, back: bool) -> bool {
    if !app.get_controls_open() {
        return false;
    }
    let c = app.global::<Controls>();
    if c.get_capturing_kb().is_empty() && c.get_pad_capturing_action().is_empty() {
        return false;
    }
    if back {
        c.invoke_cancel_capture();
    }
    true
}
