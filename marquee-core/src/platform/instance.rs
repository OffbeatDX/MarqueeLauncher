//! One launcher per user.
//!
//! Uses a named Windows mutex; a second launch finds the first one's window and
//! brings it to the front itself. Failing to set the guard up never stops the
//! launcher starting.

/// Holds the single-instance mutex for the process lifetime.
pub struct InstanceGuard(windows_sys::Win32::Foundation::HANDLE);

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: The guard owns this handle from CreateMutexW and closes
            // it once, here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

impl InstanceGuard {
    /// Windows raises the running window from the second launch itself
    /// (see [`single_instance`]), so there is nothing to listen for.
    pub fn set_on_raise(&self, _cb: impl Fn() + Send + 'static) {}
}

/// `None` when another launcher is already running; that one is brought to the
/// front instead, since launching it again is how a user asks to see it.
pub fn single_instance() -> Option<InstanceGuard> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let name = wide("Local\\MarqueeLauncher");
    // SAFETY: name is NUL-terminated and outlives the call; a null
    // security-attributes pointer means the defaults.
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // SAFETY: No preconditions. Read right after CreateMutexW, before any other
    // call can change the thread's last error.
    let err = unsafe { GetLastError() };
    // ACCESS_DENIED: an elevated instance owns it and we can't open it.
    if !h.is_null() && err != ERROR_ALREADY_EXISTS {
        return Some(InstanceGuard(h));
    }
    if h.is_null() && err != ERROR_ACCESS_DENIED {
        return Some(InstanceGuard(h)); // mutex unavailable; don't refuse to start
    }
    // SAFETY: h, if non-null, is ours from CreateMutexW and is closed only here
    // (this path never wraps it in a guard). title is NUL-terminated and
    // outlives FindWindowW; the other instance's hwnd is only passed to calls
    // that validate it.
    unsafe {
        if !h.is_null() {
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
        let title = wide(crate::touch::MAIN_WINDOW_TITLE);
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if !hwnd.is_null() {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
    None
}
