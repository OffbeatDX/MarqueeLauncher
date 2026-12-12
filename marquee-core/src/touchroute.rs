//! Which monitor the touchscreen's input lands on.
//!
//! Many Bemani games draw their subscreen on the main monitor and expect the
//! cabinet's touchscreen to land there, while the launcher's marquee window
//! (wiring/second_screen.rs) wants it on the second monitor. With the
//! "Launcher manages touch" setting on, touch is assigned to the marquee's
//! monitor while no game runs, and to the primary monitor while a game whose
//! `touch_main` option is set is running. Touches are not intercepted or
//! forwarded: the Windows touchscreen-to-display assignment itself is changed.
//!
//! Windows has no documented API for that. The "Tablet PC Settings > Setup"
//! wizard (MultiDigiMon.exe) imports an unnamed user32 export, ordinal 2532,
//! `BOOL (HANDLE pointerDevice, HMONITOR monitor)`, where the device is
//! `POINTER_DEVICE_INFO.device` from `GetPointerDevices`. It takes effect at
//! once, needs no elevation and writes nothing to the registry, so it lasts for
//! the Windows session: a replug or a reboot restores Windows' own choice. The
//! export is looked up at runtime; where it is missing the feature turns itself
//! off (one log line, and Settings says so). It may also stop working after a
//! Windows update, which README.md tells the owner.
//!
//! The decisions are pure and tested below. The state lives on the UI thread,
//! like wiring/session.rs's: the game-exit hop and `session::end` reach it
//! without a `State` to carry it.
//!
//! - `sync` is called by the second-screen poll with the marquee's monitor and
//!   the primary; it re-asserts the assignment when the topology was
//!   re-enumerated (a display change, or the touchscreen replugged: Windows
//!   then reverts to its own choice) and puts everything back when the setting
//!   or the second screen is turned off.
//! - `game_starting` / `game_ended` switch at once, from `do_launch` (before the
//!   game process starts) and `session::end` (before the launcher's window is
//!   brought back), so the switch never waits for a poll tick.
//! - `restore` puts back the assignment found the first time the launcher
//!   changed it; main.rs calls it after the event loop ends. If the launcher is
//!   killed mid-game, touch stays on the main screen until it next starts.

use crate::monitor::TouchDev;
use std::cell::RefCell;
use std::sync::Arc;
use std::time::{Duration, Instant};

type SwitchAwayHook = Arc<dyn Fn() + Send + Sync>;

/// A pointer device (`POINTER_DEVICE_INFO.device`) and an HMONITOR.
type Assignment = (isize, isize);

/// Where touch should be: `None` leaves the assignment alone. `game` is
/// `Some(wants_main)` while a game runs.
fn target(
    enabled: bool,
    game: Option<bool>,
    marquee: Option<isize>,
    primary: Option<isize>,
) -> Option<isize> {
    if !enabled {
        return None;
    }
    match game {
        Some(true) => primary,
        // No game, or one that leaves touch on the second screen.
        _ => marquee,
    }
}

/// The touchscreens that are not already on `target`, and the assignment
/// each needs. Pens, touchpads and the like are never touched.
fn moves(target: isize, devices: &[TouchDev]) -> Vec<Assignment> {
    devices
        .iter()
        .filter(|d| d.is_touch() && d.monitor != target)
        .map(|d| (d.device, target))
        .collect()
}

/// What putting `originals` back takes: devices still present and no longer
/// where they were found. A device that went away (unplugged; a replug gives
/// it Windows' choice again) has nothing to restore.
fn restores(originals: &[Assignment], devices: &[TouchDev]) -> Vec<Assignment> {
    originals
        .iter()
        .copied()
        .filter(|&(dev, mon)| {
            devices
                .iter()
                .any(|d| d.is_touch() && d.device == dev && d.monitor != mon)
        })
        .collect()
}

/// Remember where `device` is now, unless it was remembered already: what is
/// restored is the assignment found the first time the launcher changed it.
fn remember(originals: &mut Vec<Assignment>, devices: &[TouchDev], device: isize) {
    if originals.iter().any(|o| o.0 == device) {
        return;
    }
    if let Some(d) = devices.iter().find(|d| d.device == device) {
        originals.push((device, d.monitor));
    }
}

/// An assignment made this recently is not made again. `GetPointerDevices`
/// reported the new monitor straight away on the owner's machine, but if it
/// ever lags, each re-enumeration that the change itself triggers
/// (WM_POINTERDEVICECHANGE) would otherwise call again, and again. Short, so
/// a replug straight after a switch is re-asserted within a poll or two (and
/// the poll's 30s re-enumeration catches anything later).
const SETTLE: Duration = Duration::from_secs(3);

fn settled(recent: &[(Assignment, Instant)], a: Assignment, now: Instant) -> bool {
    !recent
        .iter()
        .any(|&(r, at)| r == a && now.saturating_duration_since(at) < SETTLE)
}

/// Record newly completed assignments, replacing any earlier entry for the same
/// device so a deliberate `A -> B -> A` switch within `SETTLE` is not dropped.
fn record_recent(
    recent: &mut Vec<(Assignment, Instant)>,
    moved: impl IntoIterator<Item = (Assignment, Instant)>,
) {
    for (a, at) in moved {
        recent.retain(|&((dev, _), _)| dev != a.0);
        recent.push((a, at));
    }
}

#[derive(Default)]
struct Router {
    /// The setting is on, the second screen is on, and the export exists.
    enabled: bool,
    /// `Some(wants_main)` while a game runs.
    game: Option<bool>,
    /// The marquee's monitor as of the last poll.
    marquee: Option<isize>,
    /// The last monitor the marquee was on, kept across a poll that shows no
    /// marquee, for `hold`.
    hold: Option<isize>,
    primary: Option<isize>,
    /// Where each device was the first time the launcher moved it.
    originals: Vec<Assignment>,
    recent: Vec<(Assignment, Instant)>,
    /// Called when touch is sent away from the marquee so any held contacts
    /// on the marquee window can be cancelled cleanly.
    on_switch_away: Option<SwitchAwayHook>,
}

impl Router {
    fn target(&self) -> Option<isize> {
        target(self.enabled, self.game, self.marquee, self.primary)
    }
}

thread_local! {
    static ROUTER: RefCell<Router> = RefCell::new(Router::default());
}

/// The undocumented export exists on this Windows build.
pub fn available() -> bool {
    imp::set_fn().is_some()
}

/// Register a callback invoked whenever touch routing moves away from the
/// marquee monitor (so held touch contacts on the marquee can be released).
pub fn set_on_switch_away(hook: Option<SwitchAwayHook>) {
    ROUTER.with(|r| r.borrow_mut().on_switch_away = hook);
}

/// The monitor whose choice must not change while the launcher manages touch
/// (see `monitor::decide`): the marquee's, once it has had one.
pub fn hold() -> Option<isize> {
    ROUTER.with(|r| {
        let r = r.borrow();
        r.hold.filter(|_| r.enabled)
    })
}

/// From the second-screen poll. `enabled` is the setting (the poll only gets
/// here with the second screen on; it passes false when it is off). `fresh`:
/// monitors and pointer devices were just re-enumerated, so the assignment is
/// checked and re-asserted even if nothing here changed.
pub fn sync(enabled: bool, marquee: Option<isize>, primary: Option<isize>, fresh: bool) {
    let enabled = enabled && available();
    let (changed, restore_now) = ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        let before = r.target();
        let was = r.enabled;
        r.enabled = enabled;
        r.marquee = marquee;
        r.primary = primary;
        if !enabled {
            r.hold = None;
            if was {
                log::info!(target: "touchroute", "touch management off");
            }
            return (false, !r.originals.is_empty());
        }
        if marquee.is_some() {
            r.hold = marquee;
        }
        if !was {
            log::info!(target: "touchroute", "touch management on");
        }
        (r.target() != before, false)
    });
    if restore_now {
        restore();
    } else if changed || (enabled && fresh) {
        apply();
    }
}

/// A game is about to start (the real launch, not spice2x config mode).
/// Switches at once when it wants touch on the main screen.
pub fn game_starting(wants_main: bool) {
    let changed = ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        let before = r.target();
        r.game = Some(wants_main);
        r.target() != before
    });
    if changed {
        apply();
    }
}

/// The session ended (exit, stop, crash, or a launch that failed): touch goes
/// back to the marquee. Only the first call after `game_starting` does
/// anything.
pub fn game_ended() {
    let changed = ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        let before = r.target();
        if r.game.take().is_none() {
            return false;
        }
        r.target() != before
    });
    if changed {
        apply();
    }
}

/// Put every device the launcher moved back where it was first found. On
/// quit, and when the setting or the second screen is turned off.
pub fn restore() {
    let (originals, marquee) = ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        r.recent.clear();
        (std::mem::take(&mut r.originals), r.marquee)
    });
    if originals.is_empty() {
        return;
    }
    let devices = crate::monitor::pointer_devices();
    let plan = restores(&originals, &devices);
    let mut away = false;
    for (dev, mon) in plan {
        match imp::assign(dev, mon) {
            Ok(()) => {
                log::info!(target: "touchroute", "touch restored to hmon={mon}");
                away |= Some(mon) != marquee;
            }
            Err(e) => {
                log::warn!(target: "touchroute", "couldn't restore touch to hmon={mon}: {e}")
            }
        }
    }
    if away {
        release_contacts();
    }
}

/// Bring every touchscreen to the current target.
fn apply() {
    let Some((target, marquee, game)) = ROUTER.with(|r| {
        let r = r.borrow();
        r.target().map(|t| (t, r.marquee, r.game))
    }) else {
        return;
    };
    let devices = crate::monitor::pointer_devices();
    let now = Instant::now();
    // Planned under the borrow, called outside it: the export may send
    // messages to this thread's windows, which run Slint handlers.
    let plan = ROUTER.with(|r| {
        let mut r = r.borrow_mut();
        r.recent
            .retain(|&(_, at)| now.saturating_duration_since(at) < SETTLE);
        let plan: Vec<Assignment> = moves(target, &devices)
            .into_iter()
            .filter(|&a| settled(&r.recent, a, now))
            .collect();
        for &(dev, _) in &plan {
            remember(&mut r.originals, &devices, dev);
        }
        plan
    });
    if plan.is_empty() {
        return;
    }
    let why = match game {
        Some(true) => "a game wants it on the main screen",
        Some(false) => "the game leaves it on the second screen",
        None => "the launcher is up",
    };
    let mut moved = Vec::new();
    for (dev, mon) in plan {
        let name = devices
            .iter()
            .find(|d| d.device == dev)
            .map(|d| d.product.as_str())
            .unwrap_or("");
        match imp::assign(dev, mon) {
            Ok(()) => {
                log::info!(target: "touchroute", "\"{name}\" -> hmon={mon} ({why})");
                moved.push(((dev, mon), now));
            }
            Err(e) => log::warn!(target: "touchroute", "\"{name}\" -> hmon={mon} failed: {e}"),
        }
    }
    if moved.is_empty() {
        return;
    }
    ROUTER.with(|r| record_recent(&mut r.borrow_mut().recent, moved));
    if Some(target) != marquee {
        release_contacts();
    }
}

/// Touch just left the marquee's monitor: a finger down on it now will never
/// lift there.
fn release_contacts() {
    if let Some(hook) = ROUTER.with(|r| r.borrow().on_switch_away.clone()) {
        hook();
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    /// user32.dll's export by this ordinal, as MultiDigiMon.exe imports it:
    /// (pointer device, monitor) -> BOOL.
    const SET_POINTER_DEVICE_MONITOR: usize = 2532;

    type SetFn = unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32;

    /// Looked up once; `None` (logged once) where this Windows has no such
    /// export.
    pub(super) fn set_fn() -> Option<SetFn> {
        static FN: OnceLock<Option<SetFn>> = OnceLock::new();
        *FN.get_or_init(|| {
            let f = lookup();
            if f.is_none() {
                log::info!(
                    target: "touchroute",
                    "user32 ordinal {SET_POINTER_DEVICE_MONITOR} not found: \
                     touch management is unavailable on this version of Windows"
                );
            }
            f
        })
    }

    fn lookup() -> Option<SetFn> {
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let name: Vec<u16> = "user32.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: name is NUL-terminated and outlives the call; the module
        // handle isn't retained beyond GetProcAddress below, and user32 stays
        // loaded for the life of a GUI process.
        let module = unsafe { GetModuleHandleW(name.as_ptr()) };
        if module.is_null() {
            return None;
        }
        // SAFETY: module is user32's live handle. A "name" below 0x10000 is
        // an ordinal by GetProcAddress's contract (MAKEINTRESOURCEA), so it is
        // never dereferenced.
        let p = unsafe { GetProcAddress(module, SET_POINTER_DEVICE_MONITOR as *const u8) }?;
        // SAFETY: Both are plain function pointers of the same size. The
        // export's signature is the one MultiDigiMon.exe calls it with
        // (pointer-device handle, HMONITOR) -> BOOL, in the system calling
        // convention; nothing documents it, which is why the lookup is by
        // ordinal at runtime and the feature is off where it is missing.
        Some(unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, SetFn>(p) })
    }

    /// Assign `device` to `monitor`. The error says why it failed.
    pub(super) fn assign(device: isize, monitor: isize) -> Result<(), String> {
        use windows_sys::Win32::Foundation::GetLastError;
        let Some(f) = set_fn() else {
            return Err("unavailable on this version of Windows".into());
        };
        // SAFETY: f is the non-null export resolved above. Both arguments are
        // handles passed by value, a pointer device from GetPointerDevices
        // and an HMONITOR from EnumDisplayMonitors; user32 validates them (a
        // stale one fails the call), and nothing is borrowed across it.
        let ok = unsafe { f(device as *mut c_void, monitor as *mut c_void) };
        if ok != 0 {
            Ok(())
        } else {
            // SAFETY: No preconditions; read straight after the failed call.
            Err(format!("last error {}", unsafe { GetLastError() }))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn set_fn() -> Option<()> {
        None
    }
    pub(super) fn assign(_device: isize, _monitor: isize) -> Result<(), String> {
        Err("not windows".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: isize = 1;
    const TABLET: isize = 2;

    fn dev(device: isize, kind: i32, monitor: isize) -> TouchDev {
        TouchDev {
            device,
            kind,
            monitor,
            max_contacts: 10,
            product: "Panel".into(),
        }
    }

    #[test]
    fn off_never_touches_the_assignment() {
        for game in [None, Some(false), Some(true)] {
            assert_eq!(target(false, game, Some(TABLET), Some(MAIN)), None);
        }
    }

    #[test]
    fn launcher_keeps_touch_on_the_marquee() {
        assert_eq!(target(true, None, Some(TABLET), Some(MAIN)), Some(TABLET));
    }

    #[test]
    fn a_game_that_asks_gets_the_main_screen() {
        assert_eq!(
            target(true, Some(true), Some(TABLET), Some(MAIN)),
            Some(MAIN)
        );
        // Even with no marquee shown.
        assert_eq!(target(true, Some(true), None, Some(MAIN)), Some(MAIN));
    }

    #[test]
    fn a_game_that_does_not_ask_leaves_touch_on_the_marquee() {
        assert_eq!(
            target(true, Some(false), Some(TABLET), Some(MAIN)),
            Some(TABLET)
        );
    }

    #[test]
    fn no_marquee_and_no_game_leaves_touch_alone() {
        assert_eq!(target(true, None, None, Some(MAIN)), None);
        assert_eq!(target(true, Some(false), None, Some(MAIN)), None);
    }

    #[test]
    fn only_touchscreens_not_already_there_move() {
        let devices = [
            dev(10, 3, MAIN),   // touchscreen on main: moves
            dev(11, 3, TABLET), // already there
            dev(12, 2, MAIN),   // external pen: never
            dev(13, 4, MAIN),   // touchpad: never
        ];
        assert_eq!(moves(TABLET, &devices), vec![(10, TABLET)]);
        assert!(moves(TABLET, &[dev(11, 3, TABLET)]).is_empty());
        assert!(moves(TABLET, &[]).is_empty());
    }

    #[test]
    fn the_first_assignment_seen_is_the_one_remembered() {
        let mut originals = Vec::new();
        // Found on the main monitor, sent to the tablet...
        remember(&mut originals, &[dev(10, 3, MAIN)], 10);
        // ...later seen on the tablet (our doing) and moved again.
        remember(&mut originals, &[dev(10, 3, TABLET)], 10);
        assert_eq!(originals, vec![(10, MAIN)]);
        // A device not enumerated has nothing to remember.
        remember(&mut originals, &[], 99);
        assert_eq!(originals, vec![(10, MAIN)]);
    }

    #[test]
    fn restore_puts_back_only_what_is_present_and_moved() {
        let originals = [(10, MAIN), (11, TABLET), (12, MAIN)];
        let devices = [
            dev(10, 3, TABLET), // moved by us: back to main
            dev(11, 3, TABLET), // already where it was found
                                // 12 was unplugged
        ];
        assert_eq!(restores(&originals, &devices), vec![(10, MAIN)]);
    }

    #[test]
    fn a_recent_assignment_is_not_repeated_until_it_settles() {
        let t0 = Instant::now();
        let mut recent = Vec::new();
        record_recent(&mut recent, [((10, MAIN), t0)]);
        assert!(!settled(&recent, (10, MAIN), t0 + Duration::from_secs(1)));
        assert!(settled(&recent, (10, TABLET), t0 + Duration::from_secs(1)));
        assert!(settled(&recent, (11, MAIN), t0));
        assert!(settled(&recent, (10, MAIN), t0 + SETTLE));

        // Moving A -> B replaces A's settle entry so B -> A within SETTLE still runs,
        // while a lagging duplicate of B is still suppressed.
        let t1 = t0 + Duration::from_secs(1);
        record_recent(&mut recent, [((10, TABLET), t1)]);
        assert!(!settled(
            &recent,
            (10, TABLET),
            t1 + Duration::from_millis(200)
        ));
        assert!(settled(
            &recent,
            (10, MAIN),
            t1 + Duration::from_millis(200)
        ));
    }

    #[test]
    fn a_session_switches_there_and_back() {
        // The sequence the launch path drives, minus the Win32 call.
        let mut r = Router {
            enabled: true,
            marquee: Some(TABLET),
            primary: Some(MAIN),
            ..Router::default()
        };
        assert_eq!(r.target(), Some(TABLET));
        r.game = Some(true);
        assert_eq!(r.target(), Some(MAIN));
        r.game = None; // exit, stop or crash: before a relaunch starts again
        assert_eq!(r.target(), Some(TABLET));
        r.game = Some(false);
        assert_eq!(r.target(), Some(TABLET));
    }
}
