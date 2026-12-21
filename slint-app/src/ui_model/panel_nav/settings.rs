use super::*;
use crate::{
    AppWindow, Audio, Kiosk, Nav, Platform, PrefToggle, Prefs, Servers, SettingsSlot, Sounds,
};
use slint::{ComponentHandle, Model};

// ---- Settings ------------------------------------------------------------

/// What the Settings panel is showing, as far as focus is concerned.
#[derive(Clone, Copy)]
pub(crate) struct SettingsLayout {
    pub servers: i32,
    pub attract: bool,
    pub launcher_newer: bool,
    pub second_screen: bool,
    pub monitors: usize,
    /// This Windows has what "Launcher manages touch" needs (touchroute.rs);
    /// without it a note stands where the checkbox would be.
    pub touch_routing: bool,
    /// The ASIO driver is embedded in this build.
    pub audio: bool,
    /// An Install/Update driver button is shown.
    pub audio_action: bool,
    pub audio_registered: bool,
    /// A loopback device is picked, so its volume slider is live.
    pub loopback: bool,
    pub has_pin: bool,
    /// Interface sounds are on, so their volume select is shown.
    pub ui_sounds: bool,
    /// This build runs spice2x/segatools: the Servers and spice2x cards.
    pub has_arcade: bool,
    pub has_spice_updater: bool,
    pub has_spice2tux: bool,
    /// This build has the Subscreen card.
    pub has_subscreen: bool,
    /// Only Windows offers touchscreen reassignment.
    pub has_touch_routing: bool,
    /// This build has the Sounds card.
    pub has_sounds: bool,
    /// This build has the Audio (Marquee ASIO) card.
    pub has_asio: bool,
}

/// Everything off or empty, but every card this build can show is there:
/// the Windows layout, which the tests below describe.
impl Default for SettingsLayout {
    fn default() -> Self {
        Self {
            servers: 0,
            attract: false,
            launcher_newer: false,
            second_screen: false,
            monitors: 0,
            touch_routing: false,
            audio: false,
            audio_action: false,
            audio_registered: false,
            loopback: false,
            has_pin: false,
            ui_sounds: false,
            has_arcade: true,
            has_spice_updater: true,
            has_spice2tux: false,
            has_subscreen: true,
            has_touch_routing: true,
            has_sounds: true,
            has_asio: true,
        }
    }
}

impl SettingsLayout {
    pub(super) fn of(app: &AppWindow) -> Self {
        let prefs = app.global::<Prefs>();
        let audio = app.global::<Audio>();
        let platform = app.global::<Platform>();
        Self {
            servers: app.global::<Servers>().get_names().row_count() as i32,
            attract: prefs.get_attract(),
            launcher_newer: prefs.get_launcher_newer(),
            second_screen: prefs.get_second_screen(),
            monitors: prefs.get_monitor_options().row_count(),
            touch_routing: prefs.get_touch_routing_available(),
            audio: audio.get_available(),
            audio_action: !audio.get_reg_action().is_empty(),
            audio_registered: audio.get_registered(),
            loopback: audio.get_mirror_index() > 0,
            has_pin: app.global::<Kiosk>().get_has_pin(),
            ui_sounds: app.global::<Sounds>().get_enabled(),
            has_arcade: platform.get_has_arcade(),
            has_spice_updater: platform.get_has_spice_updater(),
            has_spice2tux: platform.get_linux() && platform.get_has_spice2tux(),
            has_subscreen: platform.get_has_subscreen(),
            has_touch_routing: platform.get_has_touch_routing(),
            has_sounds: platform.get_has_sounds(),
            has_asio: platform.get_has_asio(),
        }
    }
}

/// The Settings slots on screen, top to bottom, with the row for per-server
/// slots (-1 otherwise). Matches settings-panel.slint.
pub(crate) fn settings_slots(l: &SettingsLayout) -> Vec<(SettingsSlot, i32)> {
    use SettingsSlot::*;
    let mut out: Vec<(SettingsSlot, i32)> = Vec::new();
    let push = |out: &mut Vec<(SettingsSlot, i32)>, slot| out.push((slot, -1));

    // GENERAL
    for slot in [Theme, Sort, Zoom, Fullscreen, Attract] {
        push(&mut out, slot);
    }
    if l.attract {
        push(&mut out, AttractShuffle);
    }
    push(&mut out, Autostart);
    push(&mut out, RelaunchCrash);
    push(&mut out, LauncherUpdates);
    push(&mut out, CheckLauncher);
    if l.launcher_newer {
        push(&mut out, ViewLauncherRelease);
    }

    // SECOND SCREEN
    if l.has_subscreen {
        push(&mut out, SecondScreen);
        if l.second_screen {
            push(&mut out, SecondScreenNoTouch);
            if l.monitors > 1 {
                push(&mut out, Monitor);
            }
            if l.has_touch_routing && l.touch_routing {
                push(&mut out, TouchRouting);
            }
        }
    }

    // AUDIO (Interface sounds + Marquee ASIO)
    if l.has_sounds {
        push(&mut out, UiSounds);
        if l.ui_sounds {
            push(&mut out, UiSoundLevel);
        }
    }
    if l.has_asio && l.audio {
        if l.audio_action {
            push(&mut out, AudioInstall);
        }
        if l.audio_registered {
            for slot in [
                AudioUninstall,
                AudioDriver,
                AudioBuffer,
                AudioMirror,
                OutputVolume,
            ] {
                push(&mut out, slot);
            }
            if l.loopback {
                push(&mut out, LoopbackVolume);
            }
        }
    }

    // SERVERS & SPICE2X (arcade builds only)
    if l.has_arcade {
        // The refresh icon sits in the SERVERS header, only shown with servers.
        if l.servers > 0 {
            push(&mut out, Refresh);
        }
        out.extend((0..l.servers).map(|i| (Server, i)));
        push(&mut out, AddServer);
        if l.has_spice_updater {
            for slot in [UpdateSpice, UpdateBefore, IncludePre] {
                push(&mut out, slot);
            }
            if l.has_spice2tux {
                push(&mut out, OpenSpice2tux);
            }
        }
    }

    // KIOSK: once a PIN is set, changing or removing it asks for the current
    // one in a field above the new one.
    if l.has_pin {
        push(&mut out, PinCurrent);
    }
    push(&mut out, PinField);
    push(&mut out, PinSet);
    if l.has_pin {
        push(&mut out, PinRemove);
        push(&mut out, Unlock);
    }
    for slot in [OpenLog, OpenConfig, Reload] {
        push(&mut out, slot);
    }
    out
}

/// A select in Settings: its current index and option count.
fn select_of(app: &AppWindow, slot: SettingsSlot) -> Option<(i32, usize)> {
    use SettingsSlot::*;
    let prefs = app.global::<Prefs>();
    let audio = app.global::<Audio>();
    let kiosk = app.global::<Kiosk>();
    Some(match slot {
        Theme => (prefs.get_theme_index(), prefs.get_theme_names().row_count()),
        Sort => (prefs.get_sort_index(), prefs.get_sort_names().row_count()),
        Zoom => (prefs.get_zoom_index(), prefs.get_zoom_names().row_count()),
        Monitor => (
            prefs.get_monitor_index(),
            prefs.get_monitor_options().row_count(),
        ),
        AudioDriver => (
            audio.get_driver_index(),
            audio.get_driver_options().row_count(),
        ),
        AudioBuffer => (
            audio.get_buffer_index(),
            audio.get_buffer_options().row_count(),
        ),
        AudioMirror => (
            audio.get_mirror_index(),
            audio.get_mirror_options().row_count(),
        ),
        Unlock => (
            kiosk.get_unlock_index(),
            kiosk.get_unlock_options().row_count(),
        ),
        UiSoundLevel => {
            let sounds = app.global::<Sounds>();
            (
                sounds.get_level_index(),
                sounds.get_level_names().row_count(),
            )
        }
        _ => return Option::None,
    })
}

fn apply_select(app: &AppWindow, slot: SettingsSlot, i: i32) {
    use SettingsSlot::*;
    let prefs = app.global::<Prefs>();
    let audio = app.global::<Audio>();
    match slot {
        Theme => prefs.invoke_theme_selected(i),
        Sort => prefs.invoke_sort_selected(i),
        Zoom => prefs.invoke_zoom_selected(i),
        Monitor => prefs.invoke_monitor_selected(i),
        AudioDriver => audio.invoke_driver_selected(i),
        AudioBuffer => audio.invoke_buffer_selected(i),
        AudioMirror => audio.invoke_mirror_selected(i),
        Unlock => app.global::<Kiosk>().invoke_unlock_selected(i),
        UiSoundLevel => app.global::<Sounds>().invoke_level_selected(i),
        _ => {}
    }
}

/// Selects whose every value is disruptive to pass through: the interface
/// size rescales the window, and the audio ones reopen the audio device. From
/// a controller they hold a pending value (shown in the select) until accept,
/// or until focus moves on; Back drops it.
pub(super) fn deferred(slot: SettingsSlot) -> bool {
    use SettingsSlot::*;
    matches!(slot, Zoom | AudioDriver | AudioBuffer | AudioMirror)
}

/// Set the pending value of the focused deferred select; landing back on
/// the applied value clears it.
fn set_pending(app: &AppWindow, current: i32, next: i32) {
    app.global::<Nav>()
        .set_settings_pending(if next == current { -1 } else { next });
}

/// Apply the focused select's pending value, if it has one.
pub(super) fn commit_pending(app: &AppWindow) {
    let nav = app.global::<Nav>();
    let pending = nav.get_settings_pending();
    if pending < 0 {
        return;
    }
    nav.set_settings_pending(-1);
    let slot = nav.get_settings();
    if let Some((current, len)) = select_of(app, slot) {
        if pending != current && (pending as usize) < len {
            apply_select(app, slot, pending);
        }
    }
}

/// Move Settings focus to `slot`, applying a pending select value first.
pub(super) fn focus_settings(app: &AppWindow, slot: SettingsSlot, row: i32) {
    let nav = app.global::<Nav>();
    if nav.get_settings() != slot || nav.get_settings_row() != row {
        commit_pending(app);
    }
    nav.set_settings(slot);
    nav.set_settings_row(row);
}

/// Accept in Settings. From a pad without ↑/↓, accept is the only way to
/// change a select, so on a deferred one it keeps stepping the pending value
/// (applied when focus moves on); with ↑/↓, ←/→ step it and accept applies.
pub(super) fn settings_accept(app: &AppWindow, vertical: bool) {
    use SettingsSlot::*;
    let nav = app.global::<Nav>();
    let prefs = app.global::<Prefs>();
    let audio = app.global::<Audio>();
    let servers = app.global::<Servers>();
    let slot = nav.get_settings();
    remember_settings(app);
    if let Some(key) = pref_toggle(slot) {
        prefs.invoke_toggled(key, !pref_value(app, key));
        return;
    }
    if flip_sounds(app, slot) {
        return;
    }
    if let Some((current, len)) = select_of(app, slot) {
        if !deferred(slot) {
            cycle(current, len, |i| apply_select(app, slot, i));
        } else if vertical && nav.get_settings_pending() >= 0 {
            commit_pending(app);
        } else {
            let from = match nav.get_settings_pending() {
                p if p >= 0 => p,
                _ => current,
            };
            cycle(from, len, |i| set_pending(app, current, i));
        }
        return;
    }
    match slot {
        Refresh => servers.invoke_check(),
        Server => servers.invoke_edit(nav.get_settings_row()),
        AddServer => servers.invoke_add(),
        UpdateSpice => {
            if !prefs.get_spice_updating() {
                prefs.invoke_update_spice();
            }
        }
        OpenSpice2tux => prefs.invoke_open_spice2tux(),
        AudioInstall => {
            if !audio.get_reg_busy() {
                audio.invoke_install();
            }
        }
        AudioUninstall => {
            if !audio.get_reg_busy() {
                audio.invoke_uninstall();
            }
        }
        OutputVolume | LoopbackVolume => nav.set_settings_grab(!nav.get_settings_grab()),
        // The PIN draft lives in the panel, so it acts on these itself.
        PinCurrent | PinField | PinSet | PinRemove => {
            nav.set_settings_accept(nav.get_settings_accept() + 1)
        }
        OpenLog => prefs.invoke_open_log(),
        CheckLauncher if !prefs.get_launcher_checking() && !prefs.get_launcher_opening() => {
            prefs.invoke_check_launcher()
        }
        ViewLauncherRelease if prefs.get_launcher_newer() && !prefs.get_launcher_opening() => {
            prefs.invoke_view_launcher_release()
        }
        OpenConfig => prefs.invoke_open_config(),
        Reload => prefs.invoke_reload(),
        _ => {}
    }
}

/// ←/→ on a Settings control from a source with ↑/↓: selects step (stopping
/// at the ends; a deferred one only moves its pending value), checkboxes
/// flip, sliders move. Buttons and fields have no value, so nothing happens.
pub(super) fn settings_adjust(app: &AppWindow, dir: i32) {
    use SettingsSlot::*;
    let nav = app.global::<Nav>();
    let prefs = app.global::<Prefs>();
    let slot = nav.get_settings();
    if let Some(key) = pref_toggle(slot) {
        prefs.invoke_toggled(key, !pref_value(app, key));
        return;
    }
    if flip_sounds(app, slot) {
        return;
    }
    if let Some((current, len)) = select_of(app, slot) {
        if deferred(slot) {
            let from = match nav.get_settings_pending() {
                p if p >= 0 => p,
                _ => current,
            };
            if let Some(next) = select_step(from, len, dir) {
                set_pending(app, current, next);
            }
        } else if let Some(next) = select_step(current, len, dir) {
            apply_select(app, slot, next);
        }
        return;
    }
    if matches!(slot, OutputVolume | LoopbackVolume) {
        nudge_volume(app, dir);
    }
}

/// The interface-sounds checkbox, which has its own global rather than a
/// `PrefToggle` (it is an experiment, kept apart). True when `slot` was it.
fn flip_sounds(app: &AppWindow, slot: SettingsSlot) -> bool {
    if slot != SettingsSlot::UiSounds {
        return false;
    }
    let sounds = app.global::<Sounds>();
    sounds.invoke_toggled(!sounds.get_enabled());
    true
}

pub(super) fn select_step(current: i32, len: usize, dir: i32) -> Option<i32> {
    let last = (len as i32).checked_sub(1).filter(|l| *l >= 0)?;
    let next = (current + dir).clamp(0, last);
    (next != current).then_some(next)
}

/// Settings sections, top to bottom, for page-left/right.
pub(super) fn settings_section(slot: SettingsSlot) -> u8 {
    use SettingsSlot::*;
    match slot {
        None | Theme | Sort | Zoom | Fullscreen | Attract | AttractShuffle | Autostart
        | RelaunchCrash | LauncherUpdates | CheckLauncher | ViewLauncherRelease => 0,
        SecondScreen | SecondScreenNoTouch | Monitor | TouchRouting => 1,
        UiSounds | UiSoundLevel | AudioInstall | AudioUninstall | AudioDriver | AudioBuffer
        | AudioMirror | OutputVolume | LoopbackVolume => 2,
        Refresh | Server | AddServer => 3,
        UpdateSpice | UpdateBefore | IncludePre | OpenSpice2tux => 4,
        PinCurrent | PinField | PinSet | PinRemove | Unlock => 5,
        OpenLog | OpenConfig | Reload => 6,
    }
}

/// Page-left/right in Settings: the first slot of the previous or next
/// section. Back from inside a section lands on its own first slot first,
/// as a page up would. With no focus, forward enters at the top and back at
/// the last section.
pub(super) fn section_jump(
    slots: &[(SettingsSlot, i32)],
    cur: Option<(SettingsSlot, i32)>,
    delta: i32,
) -> Option<(SettingsSlot, i32)> {
    let first_of = |sec: u8| slots.iter().copied().find(|s| settings_section(s.0) == sec);
    let at = cur.and_then(|c| slots.iter().position(|s| *s == c));
    let Some(at) = at else {
        return if delta < 0 {
            slots.last().and_then(|l| first_of(settings_section(l.0)))
        } else {
            slots.first().copied()
        };
    };
    let sec = settings_section(slots[at].0);
    if delta > 0 {
        slots[at..]
            .iter()
            .copied()
            .find(|s| settings_section(s.0) > sec)
            .or(Some(slots[at]))
    } else {
        let own = first_of(sec)?;
        if own != slots[at] {
            return Some(own);
        }
        slots[..at]
            .iter()
            .rev()
            .map(|s| settings_section(s.0))
            .next()
            .and_then(first_of)
            .or(Some(own))
    }
}

/// Page-left/right in an open panel: whole sections in Settings, one slot
/// elsewhere.
pub(crate) fn page(app: &AppWindow, delta: i32) {
    match top(app) {
        Some(Top::Settings) => {}
        Some(Top::Controls) => return controls_page(app, delta),
        _ => return nav(app, delta),
    }
    let navg = app.global::<Nav>();
    navg.set_settings_grab(false);
    let slots = settings_slots(&SettingsLayout::of(app));
    let cur = match navg.get_settings() {
        SettingsSlot::None => None,
        slot => Some((slot, navg.get_settings_row())),
    };
    let cur = cur.map(|c| survivor_or(&slots, c, delta));
    if let Some((slot, row)) = section_jump(&slots, cur, delta) {
        focus_settings(app, slot, row);
    }
    remember(&slots);
}

thread_local! {
    /// The Settings slots as of the last controller move, so a focused slot
    /// that has since gone (its button removed itself) can be followed to
    /// its nearest neighbour.
    static LAST_SETTINGS: std::cell::RefCell<Vec<(SettingsSlot, i32)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

pub(super) fn remember(slots: &[(SettingsSlot, i32)]) {
    LAST_SETTINGS.with(|l| {
        let mut l = l.borrow_mut();
        l.clear();
        l.extend_from_slice(slots);
    });
}

pub(super) fn remember_settings(app: &AppWindow) {
    remember(&settings_slots(&SettingsLayout::of(app)));
}

/// `cur` if it's still shown, else where it went (see `survivor`).
pub(super) fn survivor_or(
    slots: &[(SettingsSlot, i32)],
    cur: (SettingsSlot, i32),
    delta: i32,
) -> (SettingsSlot, i32) {
    if slots.contains(&cur) {
        return cur;
    }
    LAST_SETTINGS
        .with(|l| survivor(&l.borrow(), slots, cur, delta))
        .unwrap_or(cur)
}

/// The focused slot `cur` was in `old` and isn't in `new`: the slot that now
/// stands where it stood. Going forward, the first slot after its nearest
/// surviving predecessor (which may be one that just appeared in its place,
/// as Uninstall does for Install); going back, the last one before its
/// nearest surviving successor.
pub(super) fn survivor<T: PartialEq + Copy>(old: &[T], new: &[T], cur: T, delta: i32) -> Option<T> {
    let i = old.iter().position(|s| *s == cur)?;
    let pos = |s: &T| new.iter().position(|n| n == s);
    if delta >= 0 {
        let after = old[..i].iter().rev().find_map(pos).map_or(0, |p| p + 1);
        new.get(after).or(new.last()).copied()
    } else {
        let before = old[i + 1..].iter().find_map(pos).unwrap_or(new.len());
        before
            .checked_sub(1)
            .and_then(|b| new.get(b))
            .or(new.first())
            .copied()
    }
}

/// The Settings layout changed (a button removed itself, a section opened):
/// keep the ring on the nearest surviving control instead of on nothing.
pub(crate) fn settings_layout_changed(app: &AppWindow) {
    if !app.get_settings_open() {
        return;
    }
    let nav = app.global::<Nav>();
    let slots = settings_slots(&SettingsLayout::of(app));
    let cur = (nav.get_settings(), nav.get_settings_row());
    if cur.0 != SettingsSlot::None && !slots.contains(&cur) {
        let (slot, row) = survivor_or(&slots, cur, 1);
        // The old slot is gone, so anything pending on it goes too.
        nav.set_settings_pending(-1);
        nav.set_settings_grab(false);
        nav.set_settings(slot);
        nav.set_settings_row(row);
    }
    remember(&slots);
}

/// The on/off setting behind a checkbox slot.
pub(super) fn pref_toggle(slot: SettingsSlot) -> Option<PrefToggle> {
    Some(match slot {
        SettingsSlot::UpdateBefore => PrefToggle::UpdateBefore,
        SettingsSlot::IncludePre => PrefToggle::IncludePre,
        SettingsSlot::Fullscreen => PrefToggle::Fullscreen,
        SettingsSlot::Attract => PrefToggle::Attract,
        SettingsSlot::AttractShuffle => PrefToggle::AttractShuffle,
        SettingsSlot::SecondScreen => PrefToggle::SecondScreen,
        SettingsSlot::SecondScreenNoTouch => PrefToggle::SecondScreenNoTouch,
        SettingsSlot::TouchRouting => PrefToggle::TouchRouting,
        SettingsSlot::Autostart => PrefToggle::Autostart,
        SettingsSlot::RelaunchCrash => PrefToggle::RelaunchCrash,
        SettingsSlot::LauncherUpdates => PrefToggle::LauncherUpdates,
        _ => return None,
    })
}

fn pref_value(app: &AppWindow, key: PrefToggle) -> bool {
    let prefs = app.global::<Prefs>();
    match key {
        PrefToggle::UpdateBefore => prefs.get_update_before(),
        PrefToggle::IncludePre => prefs.get_include_pre(),
        PrefToggle::Fullscreen => prefs.get_fullscreen(),
        PrefToggle::Attract => prefs.get_attract(),
        PrefToggle::AttractShuffle => prefs.get_attract_shuffle(),
        PrefToggle::SecondScreen => prefs.get_second_screen(),
        PrefToggle::SecondScreenNoTouch => prefs.get_second_screen_no_touch(),
        PrefToggle::TouchRouting => prefs.get_touch_routing(),
        PrefToggle::Autostart => prefs.get_autostart(),
        PrefToggle::RelaunchCrash => prefs.get_relaunch_crash(),
        PrefToggle::LauncherUpdates => prefs.get_launcher_updates(),
    }
}

/// Accept on a select cycles to the next option (wraps) — the popup stays
/// touch-only, but every value is reachable with one button. (Deferred
/// selects cycle their pending value; see `settings_accept`.)
fn cycle(current: i32, len: usize, apply: impl FnOnce(i32)) {
    if len > 0 {
        apply((current + 1).rem_euclid(len as i32));
    }
}

/// Move the grabbed volume slider one step in `dir` (-1/+1).
pub(super) fn nudge_volume(app: &AppWindow, dir: i32) {
    let audio = app.global::<Audio>();
    match app.global::<Nav>().get_settings() {
        SettingsSlot::OutputVolume => {
            audio.invoke_output_volume_changed(step_volume(audio.get_output_volume(), dir))
        }
        SettingsSlot::LoopbackVolume => {
            audio.invoke_loopback_volume_changed(step_volume(audio.get_loopback_volume(), dir))
        }
        _ => app.global::<Nav>().set_settings_grab(false),
    }
}

/// One controller step of a volume slider: 5% at a time within 0..=200, and
/// never past 100% (unity) without stopping on it, so boost is a deliberate
/// extra press. Mirrors the pointer slider's snap to unity.
pub(super) fn step_volume(current: i32, dir: i32) -> i32 {
    let max = marquee_asio_shared::volume::MAX_PERCENT as i32;
    let next = (current + dir * VOLUME_STEP).clamp(0, max);
    let crosses_unity = (current < 100 && next > 100) || (current > 100 && next < 100);
    if crosses_unity {
        100
    } else {
        next
    }
}
