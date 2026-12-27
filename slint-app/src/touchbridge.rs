// The Win32 subclass, Linux winit filter and layer surface feed the same touch state machine.
#![cfg_attr(not(windows), allow(dead_code))]

use crate::monitor::MonInfo;
use crate::MarqueeWindow;
#[cfg(target_os = "linux")]
use marquee_core::touch::TouchAct as Act;
use marquee_core::touch::TouchState;
#[cfg(windows)]
pub use marquee_core::touch::{TouchAct as Act, GRID_WINDOW_TITLE, MAIN_WINDOW_TITLE, MT_SLOTS};
#[cfg(target_os = "linux")]
use slint::winit_030::winit::event::{Touch, TouchPhase, WindowEvent};
#[cfg(windows)]
use std::cell::Cell;
use std::sync::{Arc, Mutex};

pub struct Bridge {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    active: bool,
    main_hwnd: isize,
    grid_hwnd: isize,
    /// The marquee window, so the WM_TOUCH handler can re-emit the primary
    /// contact into it and publish the rest. `slint::Weak` is `Send`, and its
    /// `upgrade` returns `None` off-thread â€” but the only caller is the subclass
    /// proc, which runs on the window's own (UI) thread.
    grid: Option<slint::Weak<MarqueeWindow>>,
    touch: TouchState,
}

/// Ask the marquee whether a pinch is allowed at the current two contacts:
/// both on the bare grid, nothing on top of it, no game running. Returns false
/// when there is no second contact yet.
#[cfg(any(windows, target_os = "linux"))]
fn pinch_allowed(win: &MarqueeWindow, candidates: Option<((f32, f32), (f32, f32))>) -> bool {
    match candidates {
        Some((a, b)) => win.invoke_pinch_allowed(a.0, a.1, b.0, b.1),
        None => false,
    }
}

/// Reset the extra contacts and any pinch the marquee is showing.
fn clear_multitouch(win: &MarqueeWindow) {
    use slint::ComponentHandle;
    let mt = win.global::<crate::MultiTouch>();
    mt.set_a0(false);
    mt.set_a1(false);
    mt.set_a2(false);
    mt.set_pinch_active(false);
}

impl Bridge {
    pub fn create() -> Arc<Bridge> {
        Arc::new(Bridge {
            state: Mutex::new(State::default()),
        })
    }

    pub fn update(
        &self,
        active: bool,
        _primary: Option<MonInfo>,
        _second: Option<MonInfo>,
        grid: Option<slint::Weak<MarqueeWindow>>,
        _running: bool,
    ) {
        // A window that goes away mid-touch never delivers the UP, and the
        // window object outlives the hide â€” so drop the contacts here rather
        // than leaving a key lit or a fader grabbed when it comes back.
        let stale = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.active = active;
            let stale = if grid.is_none() && st.touch.drop_contacts().is_some() {
                st.grid.take()
            } else {
                None
            };
            st.grid = grid;
            stale
        };
        if let Some(win) = stale.and_then(|w| w.upgrade()) {
            clear_multitouch(&win);
        }
    }

    /// Touch was just assigned away from the marquee's monitor
    /// (touchroute.rs): a finger down on the marquee now will never lift
    /// there, so let go of every held contact, as if it had been cancelled. A
    /// held primary is aborted rather than released, so whatever it was
    /// pressing (a tile, a key) doesn't fire.
    pub fn release_contacts(&self) {
        let (held, win) = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (st.touch.drop_contacts(), st.grid.clone())
        };
        let (Some(primary), Some(win)) = (held, win.and_then(|w| w.upgrade())) else {
            return;
        };
        use slint::ComponentHandle;
        if primary {
            win.window()
                .dispatch_event(slint::platform::WindowEvent::PointerExited);
        }
        clear_multitouch(&win);
    }

    #[cfg(windows)]
    fn other_hwnd(&self, me: isize) -> isize {
        let s = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if me == s.main_hwnd {
            s.grid_hwnd
        } else if me == s.grid_hwnd {
            s.main_hwnd
        } else {
            0
        }
    }

    #[cfg(windows)]
    fn is_active(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active
    }

    #[cfg(windows)]
    fn is_grid(&self, hwnd: isize) -> bool {
        let g = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .grid_hwnd;
        g != 0 && g == hwnd
    }

    #[cfg(windows)]
    fn grid_window(&self) -> Option<MarqueeWindow> {
        let weak = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .grid
            .clone()?;
        weak.upgrade()
    }
}

#[cfg(not(windows))]
pub fn install_main(_bridge: &Arc<Bridge>) -> bool {
    false
}
#[cfg(not(windows))]
pub fn install_grid(_bridge: &Arc<Bridge>) -> bool {
    false
}

#[cfg(windows)]
pub fn install_grid_window(_win: &MarqueeWindow, bridge: &Arc<Bridge>) -> bool {
    install_grid(bridge)
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn install_grid_window(_win: &MarqueeWindow, _bridge: &Arc<Bridge>) -> bool {
    false
}

#[cfg(target_os = "linux")]
pub fn install_grid_window(win: &MarqueeWindow, bridge: &Arc<Bridge>) -> bool {
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    use slint::ComponentHandle;

    let weak = win.as_weak();
    let bridge = bridge.clone();
    {
        let weak = weak.clone();
        let bridge = bridge.clone();
        if crate::layer_shell::on_touch(win.window(), move |id, phase, x, y| {
            if let Some(win) = weak.upgrade() {
                handle_grid_contact(&win, &bridge, id, phase, x, y);
            }
        }) {
            return true;
        }
    }
    win.window().on_winit_window_event(move |_, event| {
        let WindowEvent::Touch(touch) = event else {
            return EventResult::Propagate;
        };
        if let Some(win) = weak.upgrade() {
            handle_grid_touch(&win, &bridge, touch);
        }
        // Even a contact beyond our slots must stay out of Slint's gesture recognizer.
        EventResult::PreventDefault
    });
    true
}

#[cfg(target_os = "linux")]
fn handle_grid_touch(win: &MarqueeWindow, bridge: &Bridge, touch: &Touch) {
    use slint::ComponentHandle;

    // Both Linux backends widen a 32-bit ID (wl_touch's i32 or XI2's detail).
    let id = touch.id as u32;
    let scale = win.window().scale_factor().max(0.01);
    let x = touch.location.x as f32 / scale;
    let y = touch.location.y as f32 / scale;
    handle_grid_contact(win, bridge, id, touch.phase, x, y);
}

/// One contact in logical pixels, from winit or the layer surface.
#[cfg(target_os = "linux")]
fn handle_grid_contact(
    win: &MarqueeWindow,
    bridge: &Bridge,
    id: u32,
    phase: TouchPhase,
    x: f32,
    y: f32,
) {
    if phase == TouchPhase::Cancelled {
        // Wayland cancels the entire sequence. Abort the press without a click
        // or a pinch commit, including when a secondary cancellation arrives first.
        bridge.release_contacts();
        return;
    }

    let down = phase == TouchPhase::Started;
    let up = phase == TouchPhase::Ended;
    let (contact, candidates) = {
        let mut st = bridge
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            st.touch.classify(id, down, up, x, y),
            st.touch.pinch_candidates(),
        )
    };
    // Both the hit test and event dispatch can call back into the bridge.
    let allowed = pinch_allowed(win, candidates);
    let pinch = bridge
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .touch
        .eval_pinch(allowed);
    for act in contact.into_iter().chain(pinch) {
        apply(win, act);
    }
}

#[cfg(windows)]
const SUBCLASS_ID: usize = 0x4D51_4C31;

#[cfg(windows)]
pub fn install_main(bridge: &Arc<Bridge>) -> bool {
    let hwnd = find_window(MAIN_WINDOW_TITLE);
    if hwnd.is_null() {
        return false;
    }
    bridge
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .main_hwnd = hwnd as isize;
    install_subclass(bridge, hwnd)
}

#[cfg(windows)]
pub fn install_grid(bridge: &Arc<Bridge>) -> bool {
    let hwnd = find_window(GRID_WINDOW_TITLE);
    if hwnd.is_null() {
        return false;
    }
    bridge
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .grid_hwnd = hwnd as isize;
    set_no_activate(hwnd);
    install_subclass(bridge, hwnd)
}

#[cfg(windows)]
fn set_no_activate(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
    };
    // SAFETY: hwnd is the launcher's own grid window, found on this thread;
    // reading and updating its extended style has no memory-safety
    // preconditions.
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        #[cfg(target_pointer_width = "64")]
        let flag = WS_EX_NOACTIVATE as isize;
        #[cfg(target_pointer_width = "32")]
        let flag = WS_EX_NOACTIVATE as i32;
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | flag);
    }
}

#[cfg(windows)]
fn install_subclass(bridge: &Arc<Bridge>, hwnd: windows_sys::Win32::Foundation::HWND) -> bool {
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;
    // Hand the window its own owning reference (Arc::into_raw = +1 refcount). This keeps
    // the Bridge alive for exactly the window's lifetime regardless of what else holds it;
    // subclass_proc reclaims it on WM_NCDESTROY. (Arc::as_ptr took no refcount, so the
    // proc could dereference a freed Bridge if every other owner dropped first.)
    let owned = Arc::into_raw(bridge.clone()) as usize;
    // SAFETY: Called on the window's own thread (find_window enumerates this
    // thread's windows), as SetWindowSubclass requires. `owned` is a strong Arc
    // reference that subclass_proc reclaims on WM_NCDESTROY.
    let ok = unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), SUBCLASS_ID, owned) != 0 };
    if !ok {
        // Install failed and the proc will never run to reclaim it â€” drop it here.
        // SAFETY: `owned` came from Arc::into_raw just above, and with no
        // subclass installed nothing else will reclaim it: this is its only
        // from_raw.
        unsafe { drop(Arc::from_raw(owned as *const Bridge)) };
    }
    ok
}

#[cfg(windows)]
pub(crate) fn find_window(title: &str) -> windows_sys::Win32::Foundation::HWND {
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::WindowsAndMessaging::EnumThreadWindows;
    let mut ctx = FindCtx {
        want: title.to_string(),
        found: std::ptr::null_mut(),
    };
    // SAFETY: The LPARAM points at `ctx`, which outlives this synchronous call;
    // enum_cb casts it back to exactly FindCtx and only runs during it.
    unsafe {
        EnumThreadWindows(
            GetCurrentThreadId(),
            Some(enum_cb),
            &mut ctx as *mut FindCtx as isize,
        );
    }
    ctx.found
}

#[cfg(windows)]
struct FindCtx {
    want: String,
    found: windows_sys::Win32::Foundation::HWND,
}

#[cfg(windows)]
unsafe extern "system" fn enum_cb(
    hwnd: windows_sys::Win32::Foundation::HWND,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::core::BOOL {
    use windows_sys::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    let ctx = &mut *(lparam as *mut FindCtx);
    let mut buf = [0u16; 96];
    let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
    if title == ctx.want {
        ctx.found = hwnd;
        return 0;
    }
    1
}

/// Handle one WM_POINTERDOWN/UPDATE/UP. Returns false to let the message fall
/// through to winit unchanged, which is the safe outcome for anything
/// unexpected.
///
/// This is the path a modern digitizer actually takes: WM_TOUCH is the legacy
/// one, and a window only sees it if it registered *and* the driver reports
/// that way. Unlike WM_TOUCH, each contact gets its own message, so there is no
/// frame to unpack â€” but for the same reason `SkipPointerFrameMessages` must
/// NOT be called, or Windows would withhold the sibling contacts' messages,
/// which are exactly the ones this is here to collect.
#[cfg(windows)]
unsafe fn handle_pointer(
    bridge: &Bridge,
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
) -> bool {
    use slint::ComponentHandle;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::Input::Pointer::{GetPointerInfo, POINTER_INFO};
    use windows_sys::Win32::UI::WindowsAndMessaging::{PT_PEN, PT_TOUCH};

    // Anything else in the range is a move: WM_POINTERUPDATE.
    const WM_POINTERDOWN: u32 = 0x0246;
    const WM_POINTERUP: u32 = 0x0247;

    let id = (wparam & 0xffff) as u32;
    let mut info: POINTER_INFO = core::mem::zeroed();
    if GetPointerInfo(id, &mut info) == 0 {
        return false;
    }
    // Mouse and touchpad pointers keep the ordinary route; this is only here to
    // demultiplex fingers.
    if info.pointerType != PT_TOUCH && info.pointerType != PT_PEN {
        return false;
    }
    let Some(win) = bridge.grid_window() else {
        return false;
    };
    let scale = win.window().scale_factor().max(0.01);

    // ptPixelLocation is already screen pixels â€” no himetric conversion needed.
    let mut pt = POINT {
        x: info.ptPixelLocation.x,
        y: info.ptPixelLocation.y,
    };
    ScreenToClient(hwnd, &mut pt);
    let (x, y) = (pt.x as f32 / scale, pt.y as f32 / scale);

    announce_once("WM_POINTER");
    let (mut acts, candidates) = {
        let mut st = bridge
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut acts: Vec<Act> = Vec::with_capacity(2);
        acts.extend(
            st.touch
                .classify(id, msg == WM_POINTERDOWN, msg == WM_POINTERUP, x, y),
        );
        (acts, st.touch.pinch_candidates())
    };
    let allowed = pinch_allowed(&win, candidates);
    {
        let mut st = bridge
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        acts.extend(st.touch.eval_pinch(allowed));
    }
    // Swallowed even when it produced nothing (a contact past the slots): the
    // point of intercepting is that Slint's own touch state stays idle, and one
    // stray Started is all it takes for it to cancel the primary and start
    // hunting for a pinch.
    for act in acts {
        apply(&win, act);
    }
    true
}

/// Say once that contacts are being intercepted, and by which route â€” a marquee
/// that still feels single-touch is otherwise indistinguishable from one whose
/// messages never reach us.
#[cfg(windows)]
fn announce_once(route: &str) {
    static ANNOUNCED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !ANNOUNCED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        log::info!(target: "touchbridge", "{route} intercepted; {MT_SLOTS} extra contacts routed");
    }
}

/// Deliver one classified contact: the primary as an ordinary pointer event,
/// the rest into the `MultiTouch` slots. Must run with the state lock released â€”
/// dispatching runs Slint callbacks, which may call back into the bridge.
#[cfg(any(windows, target_os = "linux"))]
fn apply(win: &MarqueeWindow, act: Act) {
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{ComponentHandle, LogicalPosition};

    match act {
        Act::Down(x, y) => win.window().dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(x, y),
            button: PointerEventButton::Left,
        }),
        Act::Move(x, y) => win.window().dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(x, y),
        }),
        Act::Up(x, y) => {
            win.window().dispatch_event(WindowEvent::PointerReleased {
                position: LogicalPosition::new(x, y),
                button: PointerEventButton::Left,
            });
            // Mirror Slint's own touch path: a lifted finger leaves nothing
            // hovering, so the release is followed by an exit. Without it the
            // last thing touched stays highlighted.
            win.window().dispatch_event(WindowEvent::PointerExited);
        }
        // Position first, so a widget reacting to the slot going active reads
        // coordinates that belong to this contact and not the last one.
        Act::Slot(s, down, x, y) => {
            let mt = win.global::<crate::MultiTouch>();
            match s {
                0 => {
                    mt.set_x0(x);
                    mt.set_y0(y);
                    mt.set_a0(down);
                }
                1 => {
                    mt.set_x1(x);
                    mt.set_y1(y);
                    mt.set_a1(down);
                }
                _ => {
                    mt.set_x2(x);
                    mt.set_y2(y);
                    mt.set_a2(down);
                }
            }
        }
        Act::PinchStart => {
            // Abort the primary's press so a two-finger zoom that began on a
            // tile doesn't also launch it, then flag the gesture for the grid.
            win.window().dispatch_event(WindowEvent::PointerExited);
            let mt = win.global::<crate::MultiTouch>();
            mt.set_pinch_scale(1.0);
            mt.set_pinch_active(true);
        }
        Act::PinchScale(f) => {
            win.global::<crate::MultiTouch>().set_pinch_scale(f);
        }
        Act::PinchEnd(f) => {
            win.global::<crate::MultiTouch>().set_pinch_active(false);
            win.invoke_tile_scale_pinched(f);
        }
    }
}

/// Handle a WM_TOUCH frame. Returns false to let the message fall through to
/// winit unchanged, which is the safe outcome for anything unexpected.
#[cfg(windows)]
unsafe fn handle_touch(
    bridge: &Bridge,
    hwnd: windows_sys::Win32::Foundation::HWND,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
) -> bool {
    use slint::ComponentHandle;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::Input::Touch::{
        CloseTouchInputHandle, GetTouchInputInfo, TOUCHEVENTF_DOWN, TOUCHEVENTF_UP, TOUCHINPUT,
    };

    // A frame reports every contact that changed, so the cap is on simultaneous
    // fingers, not on events.
    const MAX_CONTACTS: usize = 10;

    let count = (wparam & 0xffff).min(MAX_CONTACTS);
    if count == 0 {
        log::info!(target: "touchbridge", "WM_TOUCH with no contacts");
        return false;
    }
    let handle = lparam as *mut core::ffi::c_void;
    let mut inputs: [TOUCHINPUT; MAX_CONTACTS] = core::mem::zeroed();
    if GetTouchInputInfo(
        handle,
        count as u32,
        inputs.as_mut_ptr(),
        core::mem::size_of::<TOUCHINPUT>() as i32,
    ) == 0
    {
        // Nothing read and nothing closed â€” winit's handler can still have it.
        log::info!(target: "touchbridge", "GetTouchInputInfo failed for {count} contacts");
        return false;
    }
    // Needed both to convert coordinates and to deliver the result. Without it
    // there is nothing to dispatch into, so leave the frame to winit.
    let Some(win) = bridge.grid_window() else {
        log::info!(target: "touchbridge", "WM_TOUCH but no marquee window handle");
        return false;
    };
    let scale = win.window().scale_factor().max(0.01);
    announce_once("WM_TOUCH");

    let mut acts: Vec<Act> = Vec::with_capacity(count);
    for ti in &inputs[..count] {
        // TOUCHINPUT is in hundredths of a physical screen pixel.
        let mut pt = POINT {
            x: ti.x / 100,
            y: ti.y / 100,
        };
        ScreenToClient(hwnd, &mut pt);
        let (x, y) = (pt.x as f32 / scale, pt.y as f32 / scale);
        let candidates = {
            let mut st = bridge
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let act = st.touch.classify(
                ti.dwID,
                ti.dwFlags & TOUCHEVENTF_DOWN != 0,
                ti.dwFlags & TOUCHEVENTF_UP != 0,
                x,
                y,
            );
            acts.extend(act);
            st.touch.pinch_candidates()
        };
        // Re-evaluate the pinch after each contact so a frame that both
        // moves a finger and lands another still resolves in order, without
        // holding `bridge.state` across the Slint callback.
        let allowed = pinch_allowed(&win, candidates);
        let mut st = bridge
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        acts.extend(st.touch.eval_pinch(allowed));
    }
    CloseTouchInputHandle(handle);

    for act in acts {
        apply(&win, act);
    }
    true
}

#[cfg(windows)]
thread_local! {
    /// Set while [`minimize_alone`] minimises a window, so the subclass
    /// doesn't take the other window down with it.
    static MINIMIZING_ALONE: Cell<bool> = const { Cell::new(false) };
}

/// Minimise `hwnd` without activating anything and without the usual pairing
/// (minimising one launcher window minimises the other): the launcher gets
/// out of a game's way this way, and the marquee has to stay up for the
/// game, since its stop button, faders and keypads are what the player uses
/// during it. The WM_SIZE this raises is sent synchronously on this thread,
/// inside `ShowWindow`, so the flag covers exactly this call.
#[cfg(windows)]
pub(crate) fn minimize_alone(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWMINNOACTIVE};
    MINIMIZING_ALONE.with(|f| f.set(true));
    // SAFETY: A plain-value call; ShowWindow fails harmlessly on a stale
    // handle.
    unsafe { ShowWindow(hwnd, SW_SHOWMINNOACTIVE) };
    MINIMIZING_ALONE.with(|f| f.set(false));
}

#[cfg(windows)]
unsafe extern "system" fn subclass_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    id: usize,
    refdata: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::Foundation::{HWND, LRESULT};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        IsIconic, SetWindowPos, ShowWindow, HWND_TOP, MA_NOACTIVATE, SIZE_MINIMIZED,
        SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, WA_INACTIVE,
        WM_ACTIVATE, WM_MOUSEACTIVATE, WM_NCDESTROY, WM_SIZE,
    };
    const WM_CANCELMODE: u32 = 0x001F;
    const WM_POINTERACTIVATE: u32 = 0x024B;
    const WM_POINTERCAPTURECHANGED: u32 = 0x024C;
    const WM_TOUCH: u32 = 0x0240;
    const WM_POINTERUPDATE: u32 = 0x0245;
    const WM_POINTERDOWN: u32 = 0x0246;
    const WM_POINTERUP: u32 = 0x0247;

    if refdata == 0 {
        return DefSubclassProc(hwnd, msg, wparam, lparam);
    }

    // Window is being destroyed: detach and reclaim the owning Arc handed to us in
    // install_subclass, then stop touching `bridge`.
    if msg == WM_NCDESTROY {
        RemoveWindowSubclass(hwnd, Some(subclass_proc), id);
        let res = DefSubclassProc(hwnd, msg, wparam, lparam);
        drop(Arc::from_raw(refdata as *const Bridge));
        return res;
    }

    let bridge = &*(refdata as *const Bridge);

    if (msg == WM_POINTERCAPTURECHANGED || msg == WM_CANCELMODE) && bridge.is_grid(hwnd as isize) {
        bridge.release_contacts();
    }

    if (msg == WM_POINTERACTIVATE || msg == WM_MOUSEACTIVATE) && bridge.is_grid(hwnd as isize) {
        return MA_NOACTIVATE as LRESULT;
    }

    // Take touch away from winit before Slint can collapse it (see
    // multitouch.slint). Only the marquee: the main window has no multi-touch
    // controls, so it keeps the stock path. Both routes are handled because
    // which one a digitizer uses is not ours to choose â€” this Elan panel
    // reports through WM_POINTER, others still use legacy WM_TOUCH.
    let touch_msg = matches!(
        msg,
        WM_POINTERDOWN | WM_POINTERUPDATE | WM_POINTERUP | WM_TOUCH
    );
    if touch_msg && bridge.is_grid(hwnd as isize) {
        let handled = if msg == WM_TOUCH {
            handle_touch(bridge, hwnd, wparam, lparam)
        } else {
            handle_pointer(bridge, hwnd, msg, wparam)
        };
        if handled {
            return 0;
        }
    }

    if bridge.is_active() {
        let other = bridge.other_hwnd(hwnd as isize);
        if other != 0 {
            let other = other as HWND;
            if msg == WM_ACTIVATE && (wparam & 0xffff) != WA_INACTIVE as usize {
                if IsIconic(other) != 0 {
                    ShowWindow(other, SW_SHOWNOACTIVATE);
                }
                SetWindowPos(
                    other,
                    HWND_TOP,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            } else if msg == WM_SIZE
                && wparam == SIZE_MINIMIZED as usize
                && IsIconic(other) == 0
                && !MINIMIZING_ALONE.with(Cell::get)
            {
                ShowWindow(other, SW_SHOWMINNOACTIVE);
            }
        }
    }

    DefSubclassProc(hwnd, msg, wparam, lparam)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use slint::winit_030::winit::event::DeviceId;
    use slint::ComponentHandle;
    use std::{cell::Cell, rc::Rc};

    fn grid() -> (MarqueeWindow, Arc<Bridge>) {
        use slint::platform::WindowEvent::{Resized, ScaleFactorChanged};

        i_slint_backend_testing::init_no_event_loop();
        let win = MarqueeWindow::new().unwrap();
        win.window()
            .dispatch_event(ScaleFactorChanged { scale_factor: 2.0 });
        win.window().dispatch_event(Resized {
            size: slint::LogicalSize::new(1024.0, 768.0),
        });
        let bridge = Bridge::create();
        bridge.update(true, None, None, Some(win.as_weak()), false);
        (win, bridge)
    }

    fn touch(id: u64, phase: TouchPhase, x: f64) -> Touch {
        Touch {
            device_id: DeviceId::dummy(),
            phase,
            location: (x, 600.0).into(),
            force: None,
            id,
        }
    }

    #[test]
    fn grid_pinch_uses_logical_coordinates_and_commits_on_lift() {
        use TouchPhase::*;
        let (win, bridge) = grid();
        let committed = Rc::new(Cell::new(None));
        win.on_tile_scale_pinched({
            let committed = committed.clone();
            let bridge = bridge.clone();
            move |factor| {
                assert!(bridge.state.try_lock().is_ok());
                committed.set(Some(factor));
            }
        });
        let mt = win.global::<crate::MultiTouch>();
        handle_grid_touch(&win, &bridge, &touch(0, Started, 200.0));
        handle_grid_touch(&win, &bridge, &touch(1, Started, 400.0));
        assert!(mt.get_a0() && mt.get_pinch_active());
        assert_eq!((mt.get_x0(), mt.get_y0()), (200.0, 300.0));
        handle_grid_touch(&win, &bridge, &touch(1, Moved, 600.0));
        assert_eq!(mt.get_pinch_scale(), 2.0);
        assert_eq!(committed.get(), None);
        handle_grid_touch(&win, &bridge, &touch(1, Ended, 600.0));
        assert!(!mt.get_a0() && !mt.get_pinch_active());
        assert_eq!(committed.get(), Some(2.0));
        handle_grid_touch(&win, &bridge, &touch(0, Ended, 200.0));
    }

    #[test]
    fn game_controls_receive_independent_contacts_without_zooming() {
        use TouchPhase::*;
        let (win, bridge) = grid();
        win.set_running(true);
        let mt = win.global::<crate::MultiTouch>();
        for id in 0..=4 {
            handle_grid_touch(
                &win,
                &bridge,
                &touch(id, Started, 200.0 + id as f64 * 100.0),
            );
        }
        assert!(mt.get_a0() && mt.get_a1() && mt.get_a2());
        assert!(!mt.get_pinch_active());
        handle_grid_touch(&win, &bridge, &touch(2, Moved, 900.0));
        assert_eq!(
            (mt.get_x0(), mt.get_x1(), mt.get_x2()),
            (150.0, 450.0, 250.0)
        );
        handle_grid_touch(&win, &bridge, &touch(2, Ended, 900.0));
        assert!(mt.get_a0() && !mt.get_a1() && mt.get_a2());
        handle_grid_touch(&win, &bridge, &touch(0, Cancelled, 200.0));
        assert!(!mt.get_a0() && !mt.get_a1() && !mt.get_a2());
    }

    #[test]
    fn cancellation_aborts_the_whole_gesture_and_frees_the_primary() {
        use TouchPhase::*;
        let (win, bridge) = grid();
        win.on_tile_scale_pinched(|_| panic!("cancelled pinch committed"));
        let mt = win.global::<crate::MultiTouch>();
        handle_grid_touch(&win, &bridge, &touch(7, Started, 200.0));
        handle_grid_touch(&win, &bridge, &touch(8, Started, 400.0));
        assert!(mt.get_pinch_active());
        handle_grid_touch(&win, &bridge, &touch(8, Cancelled, 400.0));
        handle_grid_touch(&win, &bridge, &touch(7, Cancelled, 200.0));
        assert!(!mt.get_a0() && !mt.get_pinch_active());
        handle_grid_touch(&win, &bridge, &touch(9, Started, 200.0));
        assert!(!mt.get_a0());
        assert_eq!(
            bridge.state.lock().unwrap().touch.drop_contacts(),
            Some(true)
        );
    }
}
