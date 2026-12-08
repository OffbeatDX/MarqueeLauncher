//! The notification-area icon and its context menu.
//!
//! # Why a real top-level window
//!
//! The owner window is created hidden but *top-level*, not `HWND_MESSAGE`.
//! Explorer broadcasts the `TaskbarCreated` message — how an app knows to
//! re-add its icon after a shell restart — only to top-level windows, so a
//! message-only owner loses its icon permanently the first time Explorer
//! crashes.

use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NINF_KEY, NIN_SELECT, NOTIFYICONDATAW,
    NOTIFYICON_VERSION_4,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetMessageW, GetSystemMetrics, LoadIconW, LoadImageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SetForegroundWindow, SetTimer, TrackPopupMenu,
    TranslateMessage, CW_USEDEFAULT, HICON, HMENU, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR,
    LR_SHARED, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, SM_CXSMICON, SM_CYSMICON,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND,
    WM_CONTEXTMENU, WM_DESTROY, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW, WS_OVERLAPPED,
};

use marquee_asio_admin::reg::RegStatus;

use crate::app::{App, APP_NAME};
use crate::win::{wide, wide_into};
use crate::{actions, faders, settings_window};

const WINDOW_CLASS: &str = "MarqueeAsioTray";
const ICON_ID: u32 = 1;
/// The icon resource shown in the notification area: the note alone, without the
/// tile the exe's own icon (resource 1) has (see build.rs).
const TRAY_ICON_RESOURCE: usize = 2;
/// Our tray-icon callback message. Anything from `WM_APP` up is ours to define.
const WM_TRAY_ICON: u32 = WM_APP + 1;

/// Timer that re-checks registration and picks up settings written by another
/// app that fronts the driver. 1s matches the launcher's own watch cadence, so a change made in
/// one shows up in the other within about a second either way.
const POLL_TIMER_ID: usize = 1;
const POLL_INTERVAL_MS: u32 = 1000;
/// Registration is a registry read; the settings check is a `stat`. Do the
/// cheaper one every tick and the registry every fifth.
const REG_POLL_EVERY: u32 = 5;

// Menu command ids.
const CMD_FADERS: usize = 1;
const CMD_REGISTER: usize = 2;
const CMD_UNREGISTER: usize = 3;
const CMD_SETTINGS: usize = 4;
const CMD_OPEN_LOG: usize = 5;
const CMD_AUTOSTART: usize = 6;
const CMD_EXIT: usize = 7;
const CMD_ABOUT: usize = 8;

/// Explorer's "the taskbar just came back" broadcast, and the message a second
/// instance uses to ask the running one to show its faders. Both are resolved
/// at runtime, so they live in statics rather than consts.
static MSG_TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);
static MSG_SHOW_FADERS: AtomicU32 = AtomicU32::new(0);

/// The tray window, so other modules can post to it and own dialogs from it.
static TRAY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// The hidden tray window, or null before [`run`] has created it.
pub fn window() -> HWND {
    TRAY_HWND.load(Ordering::Acquire) as HWND
}

/// Name of the broadcast a second instance sends. Registered by both, which is
/// what makes them agree on the message number.
pub const SHOW_FADERS_MESSAGE: &str = "MarqueeAsioTray.ShowFaders";

pub fn show_faders_message() -> u32 {
    // SAFETY: `SHOW_FADERS_MESSAGE` is NUL-terminated via `wide`.
    unsafe { RegisterWindowMessageW(wide(SHOW_FADERS_MESSAGE).as_ptr()) }
}

/// Create the hidden owner window, add the icon, and pump messages until the
/// user picks Exit. Returns when the loop ends.
pub fn run() -> Result<(), String> {
    // SAFETY: Creates the message-only tray window, registers icon/timer, and
    // runs the Win32 message loop until `WM_QUIT`.
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let class = wide(WINDOW_CLASS);

        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class.as_ptr();
        if RegisterClassW(&wc) == 0 {
            return Err("could not register the tray window class".into());
        }

        // Top-level (see the module note) but never shown: no WS_VISIBLE, and
        // nothing ever calls ShowWindow on it.
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            wide(APP_NAME).as_ptr(),
            WS_OVERLAPPED,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err("could not create the tray window".into());
        }
        TRAY_HWND.store(hwnd as isize, Ordering::Release);

        MSG_TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            Ordering::Release,
        );
        MSG_SHOW_FADERS.store(show_faders_message(), Ordering::Release);

        add_icon(hwnd);
        if let Some(err) = App::get().take_startup_error() {
            notify("Couldn't update the driver", &err, true);
        }
        SetTimer(hwnd, POLL_TIMER_ID, POLL_INTERVAL_MS, None);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            // Tab, Shift+Tab, arrows and Esc between the settings window's
            // controls. Without this, a window of dropdowns and buttons can
            // only be driven by mouse.
            if let Some(dlg) = settings_window::dialog() {
                if windows_sys::Win32::UI::WindowsAndMessaging::IsDialogMessageW(dlg, &msg) != 0 {
                    continue;
                }
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        Ok(())
    }
}

fn app_icon() -> HICON {
    // SAFETY: Queries module instance and loads embedded or fallback system icon.
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        // At the notification area's own size, so Windows picks the image drawn for
        // it instead of scaling the 32 px one down. LR_SHARED: the system owns the
        // handle, and a second load (Explorer restarting) returns the same one.
        let tray = LoadImageW(
            hinstance,
            std::ptr::without_provenance::<u16>(TRAY_ICON_RESOURCE),
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR | LR_SHARED,
        );
        if !tray.is_null() {
            return tray as HICON;
        }
        // Resource id 1 is what winresource assigns the icon it embeds.
        let icon = LoadIconW(hinstance, ICON_ID as *const u16);
        if icon.is_null() {
            // A dev build without embedded resources still gets an icon rather
            // than an invisible tray entry.
            LoadIconW(std::ptr::null_mut(), IDI_APPLICATION)
        } else {
            icon
        }
    }
}

fn icon_data(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: `NOTIFYICONDATAW` is a POD C struct with `cbSize` set below.
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = ICON_ID;
        nid
    }
}

/// A Windows notification from the tray icon: the result of an action the
/// user started, without a modal box they have to dismiss.
pub fn notify(title: &str, text: &str, error: bool) {
    let hwnd = window();
    if hwnd.is_null() {
        return;
    }
    // SAFETY: `nid` is a fully initialized `NOTIFYICONDATAW` referencing live `hwnd`.
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_INFO;
        nid.dwInfoFlags = if error { NIIF_ERROR } else { NIIF_INFO };
        wide_into(&mut nid.szInfoTitle, title);
        wide_into(&mut nid.szInfo, text);
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn add_icon(hwnd: HWND) {
    // SAFETY: `nid` is initialized with `hwnd` and NUL-terminated tip text.
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_ICON | NIF_MESSAGE | NIF_TIP;
        nid.uCallbackMessage = WM_TRAY_ICON;
        nid.hIcon = app_icon();
        wide_into(&mut nid.szTip, &tooltip());
        Shell_NotifyIconW(NIM_ADD, &nid);
        // Version 4 gives us WM_CONTEXTMENU for the keyboard menu key and
        // screen coordinates in the callback's wParam, instead of having to
        // call GetCursorPos and hope it hasn't moved.
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        Shell_NotifyIconW(NIM_SETVERSION, &nid);
    }
}

fn update_tooltip(hwnd: HWND) {
    // SAFETY: `nid` is initialized with `hwnd` and NUL-terminated tip text.
    unsafe {
        let mut nid = icon_data(hwnd);
        nid.uFlags = NIF_TIP;
        wide_into(&mut nid.szTip, &tooltip());
        Shell_NotifyIconW(windows_sys::Win32::UI::Shell::NIM_MODIFY, &nid);
    }
}

/// Refresh the tray tooltip immediately after local settings changes.
pub fn refresh_tooltip() {
    let hwnd = window();
    if !hwnd.is_null() {
        update_tooltip(hwnd);
    }
}

fn remove_icon(hwnd: HWND) {
    // SAFETY: `nid` identifies the icon registered on `hwnd`.
    unsafe {
        let nid = icon_data(hwnd);
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn tooltip() -> String {
    let app = App::get();
    let a = app.asio.get();
    tooltip_text(&app.status(), &a)
}

/// The tooltip: the app's name and where audio goes, then the two levels.
/// Calm and short: Windows cuts it at 127 characters.
fn tooltip_text(status: &RegStatus, a: &marquee_asio_shared::AsioSettings) -> String {
    if !status.is_registered() {
        return format!("{APP_NAME} · {}", status.label());
    }
    let to = if a.output_asio_driver.is_empty() {
        "no audio interface chosen".to_string()
    } else {
        a.output_asio_driver.clone()
    };
    let loopback = if a.mirror_enabled && !a.mirror_device_id.is_empty() {
        format!("{}%", a.loopback_volume)
    } else {
        "off".into()
    };
    format!(
        "{APP_NAME} · {to}
Output {}%  ·  Loopback {loopback}",
        a.output_volume
    )
}

/// Build and run the context menu, returning the command the user picked.
fn track_menu(hwnd: HWND, x: i32, y: i32) -> usize {
    // SAFETY: Builds a popup `HMENU` with NUL-terminated item labels, runs
    // `TrackPopupMenu`, and destroys the menu before returning.
    unsafe {
        let menu: HMENU = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        let app = App::get();
        let busy = app.is_busy();
        let grey = if busy { MF_GRAYED } else { 0 };

        AppendMenuW(menu, MF_STRING | grey, CMD_FADERS, wide("&Volume").as_ptr());
        // Bold, like Windows' own tray menus: it's what a click on the icon does.
        windows_sys::Win32::UI::WindowsAndMessaging::SetMenuDefaultItem(menu, CMD_FADERS as u32, 0);
        AppendMenuW(menu, MF_STRING, CMD_SETTINGS, wide("&Settings…").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());

        // The action follows the registration state, as the settings window's
        // status note does: install, offer an update, or nothing.
        let action = match app.status() {
            RegStatus::NotRegistered => Some("&Install driver"),
            RegStatus::Stale(_) => Some("&Update driver"),
            _ => None,
        };
        if let Some(label) = action {
            AppendMenuW(menu, MF_STRING | grey, CMD_REGISTER, wide(label).as_ptr());
        }
        if app.registered() {
            AppendMenuW(
                menu,
                MF_STRING | grey,
                CMD_UNREGISTER,
                wide("U&ninstall driver").as_ptr(),
            );
        }
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN_LOG,
            wide("Open driver &log").as_ptr(),
        );

        let autostart =
            marquee_asio_admin::autostart::is_enabled(marquee_asio_admin::autostart::TRAY_VALUE);
        let check = if autostart { MF_CHECKED } else { 0 };
        AppendMenuW(
            menu,
            MF_STRING | check,
            CMD_AUTOSTART,
            wide("Start with &Windows").as_ptr(),
        );
        AppendMenuW(menu, MF_STRING, CMD_ABOUT, wide("&About…").as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(menu, MF_STRING, CMD_EXIT, wide("E&xit").as_ptr());

        // Without this the menu doesn't dismiss when the user clicks elsewhere
        // — a documented quirk of showing a menu from a tray icon.
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            x,
            y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        cmd as usize
    }
}

fn on_command(hwnd: HWND, cmd: usize) {
    match cmd {
        CMD_FADERS => faders::toggle(hwnd),
        CMD_REGISTER => actions::run_registration(hwnd, true),
        CMD_UNREGISTER => actions::run_registration(hwnd, false),
        CMD_SETTINGS => settings_window::open(hwnd),
        CMD_OPEN_LOG => actions::open_driver_log(),
        CMD_AUTOSTART => actions::toggle_autostart(),
        CMD_ABOUT => actions::show_about(),
        CMD_EXIT => {
            // SAFETY: `hwnd` is the tray window owned by this thread.
            unsafe { DestroyWindow(hwnd) };
        }
        _ => {}
    }
}

/// Called on the poll timer: pick up whatever another app changed.
fn on_poll(hwnd: HWND, tick: u32) {
    static LAST_UPDATE_ERR: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
    let app = App::get();
    let mut dirty = false;

    if let Some(err) = app.asio.take_error() {
        notify("Couldn't save settings", &err, true);
    }
    if app.asio.poll().is_some() {
        // Refresh displayed settings without reapplying an old live gain.
        // The peer already published live volume; do not replay delayed snapshots.
        faders::refresh(app);
        settings_window::refresh();
        dirty = true;
    }
    if tick.is_multiple_of(REG_POLL_EVERY) {
        if let Some(outcome) = app.retry_pending_update() {
            match outcome {
                marquee_asio_admin::reg::AutoUpdate::Updated => {
                    *LAST_UPDATE_ERR
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                    notify(
                        "Driver updated",
                        "Marquee ASIO was updated to this version.",
                        false,
                    );
                    dirty = true;
                }
                marquee_asio_admin::reg::AutoUpdate::Failed(e) => {
                    let mut last = LAST_UPDATE_ERR
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if last.as_deref() != Some(&e) {
                        notify("Couldn't update the driver", &e, true);
                        *last = Some(e);
                    }
                }
                marquee_asio_admin::reg::AutoUpdate::Current => {
                    *LAST_UPDATE_ERR
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
                }
                marquee_asio_admin::reg::AutoUpdate::Deferred
                | marquee_asio_admin::reg::AutoUpdate::NeedsElevation => {}
            }
        }
        if app.refresh_status() {
            settings_window::refresh();
            dirty = true;
        }
    }
    if dirty {
        update_tooltip(hwnd);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // Explorer restarted and threw away every tray icon; put ours back.
    if msg != 0 && msg == MSG_TASKBAR_CREATED.load(Ordering::Acquire) {
        add_icon(hwnd);
        return 0;
    }
    // A second instance asked us to surface, instead of starting itself.
    if msg != 0 && msg == MSG_SHOW_FADERS.load(Ordering::Acquire) {
        faders::show(hwnd);
        return 0;
    }

    match msg {
        WM_TRAY_ICON => {
            // Version 4: the event is in the low word of lParam and the click
            // position is in wParam, already in screen coordinates.
            let event = (lparam & 0xFFFF) as u32;
            let x = (wparam & 0xFFFF) as u16 as i16 as i32;
            let y = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
            match event {
                // NIN_SELECT is a plain click; the KEY variant is the keyboard
                // equivalent. Both mean "show me the thing".
                e if e == NIN_SELECT || e == (NIN_SELECT | NINF_KEY) => faders::toggle(hwnd),
                e if e == WM_CONTEXTMENU => {
                    let cmd = track_menu(hwnd, x, y);
                    if cmd != 0 {
                        on_command(hwnd, cmd);
                    }
                }
                _ => {}
            }
            0
        }
        WM_COMMAND => {
            on_command(hwnd, wparam & 0xFFFF);
            0
        }
        // A registration worker finished; its own message box has already been
        // shown, so this just brings the icon's state up to date.
        crate::actions::WM_REG_DONE => {
            App::get().refresh_status();
            settings_window::refresh();
            update_tooltip(hwnd);
            0
        }
        // Light/dark or accent changed: menus pick it up on the next open, the
        // popup on its next paint.
        WM_SETTINGCHANGE => {
            crate::theme::follow_system_theme_for_menus();
            faders::refresh(App::get());
            0
        }
        WM_TIMER if wparam == POLL_TIMER_ID => {
            static TICK: AtomicU32 = AtomicU32::new(0);
            on_poll(hwnd, TICK.fetch_add(1, Ordering::Relaxed).wrapping_add(1));
            0
        }
        WM_DESTROY => {
            // Flush before the settings handle is dropped: a fader moved in the
            // last quarter-second is still sitting in the debounce.
            App::get().asio.flush();
            settings_window::destroy();
            remove_icon(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Where the tray icon is on screen, for positioning the popup. Falls back to
/// the cursor, which is where the user just clicked anyway.
pub fn icon_anchor(hwnd: HWND) -> (i32, i32) {
    // SAFETY: `id`, `rc`, and `pt` are POD structs initialized on the stack.
    unsafe {
        let mut id: windows_sys::Win32::UI::Shell::NOTIFYICONIDENTIFIER = std::mem::zeroed();
        id.cbSize =
            std::mem::size_of::<windows_sys::Win32::UI::Shell::NOTIFYICONIDENTIFIER>() as u32;
        id.hWnd = hwnd;
        id.uID = ICON_ID;
        let mut rc = std::mem::zeroed();
        if windows_sys::Win32::UI::Shell::Shell_NotifyIconGetRect(&id, &mut rc) == 0 {
            return ((rc.left + rc.right) / 2, rc.top);
        }
        let mut pt: POINT = std::mem::zeroed();
        if windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) != 0 {
            (pt.x, pt.y)
        } else {
            (0, 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tooltip_says_where_audio_goes_and_fits() {
        let mut a = marquee_asio_shared::AsioSettings {
            output_asio_driver: "Focusrite USB ASIO".into(),
            ..Default::default()
        };
        let t = tooltip_text(&RegStatus::Registered, &a);
        assert_eq!(
            t,
            "Marquee ASIO · Focusrite USB ASIO
Output 100%  ·  Loopback off"
        );
        a.mirror_enabled = true;
        a.mirror_device_id = "cable".into();
        assert!(tooltip_text(&RegStatus::Registered, &a).ends_with("Loopback 100%"));
        let t = tooltip_text(&RegStatus::NotRegistered, &a);
        assert_eq!(t, "Marquee ASIO · Driver not installed");
        // szTip holds 128 UTF-16 units including the terminator; a long but
        // real interface name still fits whole.
        a.output_asio_driver = "Universal Audio Thunderbolt ASIO Driver (x64)".into();
        assert!(
            tooltip_text(&RegStatus::Registered, &a)
                .encode_utf16()
                .count()
                <= 127
        );
    }
}
