//! Small Win32 helpers shared by the tray, the fader popup and the settings
//! window. Nothing here is app-specific.

use windows_sys::Win32::Foundation::{LPARAM, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};

/// NUL-terminated UTF-16, as every `...W` entry point wants.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Copy a string into a fixed-size UTF-16 field, truncating and always leaving
/// room for the terminator. Used for the tray tooltip.
pub fn wide_into(dst: &mut [u16], s: &str) {
    if dst.is_empty() {
        return;
    }
    let src: Vec<u16> = s.encode_utf16().take(dst.len() - 1).collect();
    dst[..src.len()].copy_from_slice(&src);
    dst[src.len()] = 0;
}

/// Build a fixed-size NUL-terminated UTF-16 array. Assigning the array by value
/// avoids taking an unaligned reference into `#[repr(packed)]` Win32 structs
/// (such as `NOTIFYICONDATAW` on 32-bit Windows).
pub fn wide_array<const N: usize>(s: &str) -> [u16; N] {
    let mut buf = [0u16; N];
    wide_into(&mut buf, s);
    buf
}

/// Mouse position packed into an `LPARAM`, as the mouse messages deliver it.
/// Signed 16-bit: coordinates go negative on a monitor left of the primary.
pub fn lparam_point(lp: LPARAM) -> (i32, i32) {
    (
        (lp & 0xFFFF) as u16 as i16 as i32,
        ((lp >> 16) & 0xFFFF) as u16 as i16 as i32,
    )
}

/// The work area (screen minus taskbar) of the monitor nearest a point.
pub fn work_area_at(x: i32, y: i32) -> RECT {
    // SAFETY: `MonitorFromPoint` takes a `POINT` by value and always returns a valid `HMONITOR` with `MONITOR_DEFAULTTONEAREST`.
    let mon = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST) };
    monitor_work_area(mon)
}

fn monitor_work_area(mon: HMONITOR) -> RECT {
    // SAFETY: `mi` is zero-initialized with `cbSize` set for `GetMonitorInfoW`.
    unsafe {
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon, &mut mi) != 0 {
            mi.rcWork
        } else {
            // No monitor info: a 1080p-ish guess beats a zero rect, which would
            // clamp every window to the top-left corner.
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

/// Move a rect of `w` x `h` so it sits fully inside `area`, preferring the
/// requested position. Keeps the fader popup on-screen whichever edge the
/// taskbar is on.
pub fn clamp_to(area: RECT, x: i32, y: i32, w: i32, h: i32) -> (i32, i32) {
    let x = x.min(area.right - w).max(area.left);
    let y = y.min(area.bottom - h).max(area.top);
    (x, y)
}

/// Put `text` on the clipboard as Unicode text. Returns whether it worked (the
/// clipboard can be held open by another app for a moment).
pub fn set_clipboard_text(owner: windows_sys::Win32::Foundation::HWND, text: &str) -> bool {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
    };
    use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
    let data = wide(text);
    let bytes = data.len() * 2;
    // SAFETY: Clipboard is opened/closed within this block; `mem` is non-null
    // and locked for `data.len()` `u16` elements before copy, and freed on failure.
    unsafe {
        if OpenClipboard(owner) == 0 {
            return false;
        }
        EmptyClipboard();
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        let mut ok = false;
        if !mem.is_null() {
            let dst = GlobalLock(mem) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(data.as_ptr(), dst, data.len());
                GlobalUnlock(mem);
                // On success the clipboard owns the memory.
                ok = !SetClipboardData(CF_UNICODETEXT as u32, mem).is_null();
            }
            if !ok {
                GlobalFree(mem);
            }
        }
        CloseClipboard();
        ok
    }
}

/// Effective DPI for `hwnd`, falling back to 96 if unavailable.
pub fn dpi_for(hwnd: windows_sys::Win32::Foundation::HWND) -> u32 {
    // SAFETY: `GetDpiForWindow` returns 0 if `hwnd` is null/invalid, handled below.
    let dpi = unsafe { windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
    if dpi == 0 {
        96
    } else {
        dpi
    }
}

/// Scale a value designed at 96 DPI to the given DPI.
pub fn dpi_scale(value: i32, dpi: u32) -> i32 {
    (value as i64 * dpi as i64 / 96) as i32
}
