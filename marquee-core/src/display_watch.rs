//! Hidden window that listens for display / pointer-device topology changes so the
//! second-screen wiring only re-enumerates monitors when something actually changed,
//! instead of running EnumDisplayMonitors + GetPointerDevices on every poll tick.
//!
//! WM_DISPLAYCHANGE and WM_DEVICECHANGE are only broadcast to top-level windows, so
//! this creates a real (never shown) window rather than a message-only one, and
//! registers for WM_POINTERDEVICECHANGE to catch touch digitizer hot-plug.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub struct DisplayWatch {
    dirty: Arc<AtomicBool>,
}

impl DisplayWatch {
    /// True when the display/pointer topology may have changed since the last call.
    /// Clears the flag.
    pub fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::Relaxed)
    }
}

#[cfg(windows)]
pub fn start() -> DisplayWatch {
    let dirty = Arc::new(AtomicBool::new(false));
    {
        let flag = dirty.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("display-watch".into())
            .spawn(move || run(flag))
        {
            log::warn!(target: "monitor", "display-watch thread failed to start: {e}");
        }
    }
    DisplayWatch { dirty }
}

#[cfg(not(windows))]
pub fn start() -> DisplayWatch {
    DisplayWatch {
        dirty: Arc::new(AtomicBool::new(false)),
    }
}

#[cfg(windows)]
fn run(flag: Arc<AtomicBool>) {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::Controls::RegisterPointerDeviceNotifications;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, RegisterClassW,
        TranslateMessage, MSG, WM_DEVICECHANGE, WM_DISPLAYCHANGE, WM_POINTERDEVICECHANGE,
        WNDCLASSW,
    };

    // Single watcher per process; the wndproc can't capture, so the flag lives in a static.
    static FLAG: std::sync::OnceLock<Arc<AtomicBool>> = std::sync::OnceLock::new();
    let _ = FLAG.set(flag);

    unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if matches!(
            m,
            WM_DISPLAYCHANGE | WM_DEVICECHANGE | WM_POINTERDEVICECHANGE
        ) {
            if let Some(f) = FLAG.get() {
                f.store(true, Ordering::Relaxed);
            }
        }
        // SAFETY: Forwards this window procedure's own arguments unchanged, as
        // it must for messages it doesn't consume.
        unsafe { DefWindowProcW(h, m, w, l) }
    }

    let class: Vec<u16> = "MarqueeDisplayWatch\0".encode_utf16().collect();
    // SAFETY: A null module name asks for this exe's own handle; nothing is
    // retained.
    let hinst = unsafe { GetModuleHandleW(null()) };
    let wc = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0,
        cbWndExtra: 0,
        hInstance: hinst,
        hIcon: null_mut(),
        hCursor: null_mut(),
        hbrBackground: null_mut(),
        lpszMenuName: null(),
        lpszClassName: class.as_ptr(),
    };
    // SAFETY: wc is fully initialised and only borrowed; RegisterClassW copies
    // it and the class name. A failure surfaces as CreateWindowExW returning
    // null, handled below.
    unsafe { RegisterClassW(&wc) };
    // SAFETY: Every pointer argument is null or `class`, a NUL-terminated name
    // that outlives the call, and hinst is this module. A null result is
    // checked.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            0, // top-level, no WS_VISIBLE — receives broadcasts without ever showing
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        )
    };
    if hwnd.is_null() {
        log::warn!(target: "monitor", "display-watch window failed; falling back to slow re-enumeration");
        return;
    }
    // Touch digitizer hot-plug doesn't fire WM_DISPLAYCHANGE; opt into pointer notifications.
    // SAFETY: hwnd is the live window just created on this thread.
    unsafe { RegisterPointerDeviceNotifications(hwnd, 0) };

    // SAFETY: MSG is plain data; all-zero is valid, and it is only read after
    // GetMessageW fills it.
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    // SAFETY: msg is a local that outlives the call; a null hwnd means any
    // window of this thread.
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        // SAFETY: msg was just filled in by GetMessageW.
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
