use crate::AppWindow;
pub use marquee_core::hotkey_parse::is_supported;
#[cfg(windows)]
use marquee_core::hotkey_parse::parse_hotkey;

#[cfg(not(windows))]
pub fn install(_app: &AppWindow, _combo: &str) {}
#[cfg(not(windows))]
pub fn apply(_app: &AppWindow, _combo: &str) {}

#[cfg(windows)]
const HOTKEY_ID: i32 = 0xB001;
#[cfg(windows)]
const SUBCLASS_ID: usize = 0x4D51_4C32;
#[cfg(windows)]
static SUBCLASSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
pub fn install(app: &AppWindow, combo: &str) {
    apply(app, combo);
}

#[cfg(windows)]
pub fn apply(app: &AppWindow, combo: &str) {
    use slint::ComponentHandle;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;

    let hwnd = crate::touchbridge::find_window(crate::touchbridge::MAIN_WINDOW_TITLE);
    if hwnd.is_null() {
        log::warn!(target: "hotkey", "main window not found — force-stop disabled");
        return;
    }
    // SAFETY: hwnd is the launcher's own window, found on this thread.
    // Unregistering an id that isn't registered just fails.
    unsafe {
        UnregisterHotKey(hwnd, HOTKEY_ID);
    }
    let Some((mods, vk)) = parse_hotkey(combo) else {
        log::warn!(target: "hotkey", "\"{combo}\" empty/unparseable — disabled");
        return;
    };
    // SAFETY: RegisterHotKey takes plain values for our own window.
    // SetWindowSubclass is called from the window's own thread, as it requires,
    // and only once per process (SUBCLASSED). Its refdata is a leaked
    // Box<Weak<AppWindow>> that is never freed, so it is valid for every
    // hotkey_proc call, and those run on this same UI thread, the only one that
    // touches the Weak.
    unsafe {
        if RegisterHotKey(hwnd, HOTKEY_ID, mods, vk) == 0 {
            log::warn!(target: "hotkey", "RegisterHotKey failed for \"{combo}\" (already in use?)");
            return;
        }
        if !SUBCLASSED.swap(true, Ordering::SeqCst) {
            let weak = Box::into_raw(Box::new(app.as_weak())) as usize;
            if SetWindowSubclass(hwnd, Some(hotkey_proc), SUBCLASS_ID, weak) == 0 {
                // Install failed; reclaim the leaked Weak and leave SUBCLASSED clear.
                drop(Box::from_raw(weak as *mut slint::Weak<AppWindow>));
                SUBCLASSED.store(false, Ordering::SeqCst);
            }
        }
    }
    log::info!(target: "hotkey", "registered \"{combo}\"");
}

#[cfg(windows)]
unsafe extern "system" fn hotkey_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    id: usize,
    refdata: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_HOTKEY, WM_NCDESTROY};

    if msg == WM_HOTKEY && wparam == HOTKEY_ID as usize {
        let weak = &*(refdata as *const slint::Weak<AppWindow>);
        if let Some(app) = weak.upgrade() {
            log::info!(target: "hotkey", "pressed → stop");
            app.invoke_stop();
        }
        return 0;
    }
    if msg == WM_NCDESTROY {
        let _ = RemoveWindowSubclass(hwnd, Some(hotkey_proc), id);
        SUBCLASSED.store(false, std::sync::atomic::Ordering::SeqCst);
        if refdata != 0 {
            drop(Box::from_raw(refdata as *mut slint::Weak<AppWindow>));
        }
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}
