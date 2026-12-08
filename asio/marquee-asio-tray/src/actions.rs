//! Menu actions that touch the system: registration, the driver log, autostart.

use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, PostMessageW, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, SW_SHOWNORMAL, WM_APP,
};

use crate::app::{App, APP_NAME};
use crate::win::wide;

/// Posted back to the tray window when a registration worker finishes, so the
/// result is handled on the UI thread rather than the worker's.
pub const WM_REG_DONE: u32 = WM_APP + 2;

/// Register or unregister, off the UI thread.
///
/// Elevation is per-action: both apps ship `asInvoker`, so this relaunches its
/// own exe with a hidden flag and waits. That can sit on a UAC prompt for as
/// long as the user takes to answer it, which is why it can't run inline.
pub fn run_registration(hwnd: HWND, register: bool) {
    let app = App::get();
    if !app.try_begin_busy() {
        return;
    }
    // HWND is a raw pointer and so not Send; the window lives for the whole
    // process, and we only ever post to it, so carry it as an integer.
    let hwnd_bits = hwnd as isize;
    std::thread::spawn(move || {
        let result = if is_elevated() {
            match if register {
                marquee_asio_admin::reg::register_driver()
            } else {
                marquee_asio_admin::reg::unregister_driver()
            } {
                Ok(()) => Ok(String::new()),
                Err(e) => Err(e),
            }
        } else {
            match marquee_asio_admin::reg::request_elevated(register) {
                Ok(r) if r.ok => Ok(String::new()),
                Ok(r) => Err(r.message),
                Err(e) => Err(e),
            }
        };

        let app = App::get();
        app.refresh_status();
        // Registering makes the driver usable; make sure the config it reads at
        // startup reflects the current settings rather than a stale file.
        if register && result.is_ok() {
            app.publish_driver_config();
        }
        app.end_busy();

        // A notification rather than a modal box: the settings window's status
        // card already shows the new state, and a success needs no dismissing.
        match &result {
            Ok(_) if register => crate::tray::notify(
                "Driver installed",
                "Apps can now select Marquee ASIO.",
                false,
            ),
            Ok(_) => crate::tray::notify("Driver uninstalled", "Marquee ASIO was removed.", false),
            Err(e) => crate::tray::notify(
                if register {
                    "Couldn't install the driver"
                } else {
                    "Couldn't uninstall the driver"
                },
                e,
                true,
            ),
        }
        // SAFETY: `hwnd_bits` is the tray window handle, which stays valid for
        // the process lifetime; `PostMessageW` is thread-safe.
        unsafe {
            PostMessageW(hwnd_bits as HWND, WM_REG_DONE, 0, 0);
        }
    });
}

pub fn open_driver_log() {
    let path = marquee_asio_shared::driver_log_path();
    if !path.exists() {
        crate::tray::notify(
            "No driver log yet",
            "It appears the first time an app uses the driver.",
            false,
        );
        return;
    }
    // SAFETY: `"open"` and the path string are NUL-terminated UTF-16 buffers.
    unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide("open").as_ptr(),
            wide(&path.to_string_lossy()).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn toggle_autostart() {
    use marquee_asio_admin::autostart::{is_enabled, set_enabled, TRAY_VALUE};
    let next = !is_enabled(TRAY_VALUE);
    if let Err(e) = set_enabled(TRAY_VALUE, next) {
        crate::tray::notify("Couldn't change autostart", &e.to_string(), true);
    }
}

fn message_box(text: &str, style: u32) {
    // SAFETY: `text` and `APP_NAME` are NUL-terminated UTF-16 buffers.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wide(text).as_ptr(),
            wide(APP_NAME).as_ptr(),
            style | MB_OK,
        );
    }
}

pub fn error_box(text: &str) {
    message_box(text, MB_ICONERROR);
}

/// What the About box says: the build, the licence and where the source is,
/// as the GPL asks of every copy.
pub fn about_text() -> String {
    [
        format!("{APP_NAME} {}", crate::app::APP_VERSION),
        "Copyright © 2026 Offbeat.".into(),
        format!(
            "{APP_NAME} is free software: you may use, share and change it under the \
             GNU General Public License, version 3 or later. It comes with no warranty."
        ),
        format!("Source code: {}", env!("CARGO_PKG_REPOSITORY")),
        "It is built on open-source software, listed in THIRD-PARTY-NOTICES.txt.".into(),
        "ASIO is a trademark and software of Steinberg Media Technologies GmbH.".into(),
    ]
    .join("\n\n")
}

pub fn show_about() {
    message_box(&about_text(), MB_ICONINFORMATION);
}

/// Whether this process is running elevated, so registration can skip the
/// relaunch.
#[cfg(windows)]
pub fn is_elevated() -> bool {
    marquee_asio_admin::reg::is_elevated()
}
