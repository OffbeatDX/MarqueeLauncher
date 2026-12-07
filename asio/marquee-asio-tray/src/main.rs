//! **Marquee ASIO** — a tray control panel for the Marquee ASIO driver.
//!
//! Registers and unregisters the driver, exposes its settings, and puts the
//! output and loopback faders one click away. Usable with no launcher
//! installed; when Marquee Launcher *is* installed the two share their state
//! rather than fighting over it:
//!
//! * **Registration** lives in HKLM, so it is machine-global already. Both apps
//!   re-read it on a timer, so either one's register shows up in the other.
//! * **Settings** live in `asio-settings.json` under `%APPDATA%\MarqueeASIO`
//!   — the same fixed location the driver handoff files use, because neither
//!   app can assume where the other keeps its own config.
//! * **Volumes** additionally go through a shared-memory block the running
//!   driver reads, which is what makes a fader audible mid-game. Whichever app
//!   starts first creates it; the other joins without re-seeding.
//!
//! Pure Win32 by design. This runs resident in the background, so it has no
//! business holding a windowing runtime and a GPU context open for two faders.

#![cfg_attr(windows, windows_subsystem = "windows")]
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

#[cfg(windows)]
mod actions;
#[cfg(windows)]
mod app;
#[cfg(windows)]
mod faders;
#[cfg(windows)]
mod settings_window;
#[cfg(windows)]
mod theme;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod win;

#[cfg(not(windows))]
fn main() {
    eprintln!("Marquee ASIO is Windows-only.");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() {
    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, HANDLE,
    };
    use windows_sys::Win32::System::Threading::CreateMutexW;

    // Named before handle_cli, because the elevated child that does the
    // registering is this same exe and stamps the driver files with its name.
    marquee_asio_admin::reg::set_app_identity("Marquee ASIO Tray", app::APP_VERSION);

    // Relaunched elevated to (un)register: do just that and exit.
    if let Some(code) = marquee_asio_admin::reg::handle_cli() {
        std::process::exit(code);
    }

    // Per-monitor DPI is declared in the manifest (build.rs). Set it here too
    // for the manifest-less dev build, so the popup isn't bitmap-stretched.
    // SAFETY: Passing the documented constant `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2`.
    unsafe {
        use windows_sys::Win32::UI::HiDpi::{
            SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        };
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // Single instance. A tray app that can be started twice gives you two
    // icons that fight over the same settings file. The mutex is held for the
    // process lifetime — dropping the handle would let a second instance in.
    // SAFETY: `"Local\\MarqueeAsioTray"` is NUL-terminated; handle is closed below if unused.
    let mutex: HANDLE = unsafe {
        CreateMutexW(
            std::ptr::null(),
            1,
            win::wide("Local\\MarqueeAsioTray").as_ptr(),
        )
    };
    // SAFETY: Reads the thread-local error immediately after `CreateMutexW`.
    let err = unsafe { GetLastError() };
    // ERROR_ACCESS_DENIED when mutex is null means an elevated copy already owns it.
    let already_running =
        err == ERROR_ALREADY_EXISTS || (mutex.is_null() && err == ERROR_ACCESS_DENIED);
    if already_running {
        // Starting it again is how a user asks for the faders, so hand the
        // request to the instance that owns the icon instead of refusing.
        // SAFETY: Broadcasts a registered message and closes `mutex` if non-null.
        unsafe {
            use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, HWND_BROADCAST};
            PostMessageW(HWND_BROADCAST, tray::show_faders_message(), 0, 0);
            if !mutex.is_null() {
                CloseHandle(mutex);
            }
        }
        return;
    }

    // Menus (the tray's) and control scrollbars follow the system theme.
    theme::follow_system_theme_for_menus();
    app::App::init();
    if let Err(e) = tray::run() {
        actions::error_box(&e);
    }

    // SAFETY: `mutex` is owned by this instance and closed once on exit.
    unsafe {
        if !mutex.is_null() {
            CloseHandle(mutex);
        }
    }
}
