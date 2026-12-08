//! The full Marquee ASIO settings window.
//!
//! This is what makes the tray app a standalone utility rather than a remote
//! control: without an audio interface and a buffer size, a registered driver
//! has nowhere to send its audio.
//!
//! # Look
//!
//! The Marquee settings card language: the
//! app's icon, name and a calm line about what it does; a status note on top
//! (accent-washed when something needs doing, a plain surface when all is
//! well); then 12 px cards, each a heading and rows divided by hairlines that
//! stop short of the card's edge. A row is a title and a quiet explanation on
//! the left with its control on the right.
//!
//! Everything that is only text (headings, row titles, explanations, the
//! driver-name chip) is painted; the interactive parts are native controls, so
//! keyboard navigation and screen-reader focus still work:
//!
//! * dropdowns are standard `COMBOBOX`es, given the Common Controls v6 dark
//!   visual style when Windows is in dark mode;
//! * buttons are owner-drawn `BUTTON`s, painted as the family's pill buttons
//!   (accent for the primary action) while keeping button semantics.
//!
//! Changing anything here also rewrites `asio.json`, the file the driver reads
//! when an app opens it.

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Mutex;

use marquee_asio_admin::reg::RegStatus;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateSolidBrush, DeleteObject, InvalidateRect, SetBkColor, SetTextColor, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, HBRUSH, HDC,
    HGDIOBJ,
};
use windows_sys::Win32::UI::Controls::{
    DRAWITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE,
};
use windows_sys::Win32::UI::HiDpi::AdjustWindowRectExForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextW, IsWindowVisible, KillTimer, LoadCursorW, LoadIconW, RegisterClassW,
    SendMessageW, SetForegroundWindow, SetTimer, SetWindowPos, SetWindowTextW, ShowWindow,
    BS_OWNERDRAW, CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_GETDROPPEDSTATE,
    CB_RESETCONTENT, CB_SETCURSEL, CB_SETITEMHEIGHT, CW_USEDEFAULT, GWLP_HINSTANCE, GWL_EXSTYLE,
    GWL_STYLE, IDCANCEL, IDC_ARROW, IDI_APPLICATION, SWP_NOACTIVATE, SWP_NOZORDER, SW_HIDE,
    SW_SHOW, WINDOW_EX_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORLISTBOX, WM_DPICHANGED, WM_DRAWITEM,
    WM_ERASEBKGND, WM_MOUSEMOVE, WM_PAINT, WM_SETFONT, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSW,
    WS_CAPTION, WS_CHILD, WS_CLIPCHILDREN, WS_EX_APPWINDOW, WS_EX_CONTROLPARENT, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

use crate::app::{App, APP_NAME, APP_VERSION};
use crate::theme::{self, glyph, palette, Fonts, Palette};
use crate::win::{dpi_for, dpi_scale, wide};

const WINDOW_CLASS: &str = "MarqueeAsioSettings";

/// What the header says the app does.
const SUBTITLE: &str =
    "Routes ASIO audio through your audio interface, with live volume control and optional loopback.";

/// Control ids.
const ID_DRIVER: usize = 100;
const ID_BUFFER: usize = 101;
const ID_MIRROR: usize = 102;
const ID_LOGLEVEL: usize = 103;
const ID_ACTION: usize = 110;
const ID_UNREGISTER: usize = 111;
const ID_COPY: usize = 112;
const ID_OPEN_LOG: usize = 113;

const COMBOS: [usize; 4] = [ID_DRIVER, ID_BUFFER, ID_MIRROR, ID_LOGLEVEL];
const BUTTONS: [usize; 4] = [ID_ACTION, ID_UNREGISTER, ID_COPY, ID_OPEN_LOG];

/// Resets the Copy button's "Copied" confirmation.
const TIMER_COPIED: usize = 1;

const LOG_LEVELS: &[&str] = &["off", "error", "info", "debug"];
const LOG_LABELS: &[&str] = &["Off", "Errors only", "Normal", "Detailed"];

/// The name apps list the driver under, for the copyable chip.
const DRIVER_NAME: &str = marquee_asio_shared::DRIVER_NAME;

/// The window, or 0 if it has never been opened.
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// Endpoint ids for the loopback combo, in the order they were added. The combo
/// only stores display names, and ids are what actually get persisted.
static MIRROR_IDS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Downstream driver names, likewise.
static DRIVER_NAMES: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// Fonts for the DPI the window is at. Controls keep a handle to theirs, so
/// these live until the next DPI change replaces them.
static FONTS: Mutex<Option<(u32, Fonts)>> = Mutex::new(None);
/// Background brush for dropdown lists, rebuilt when the theme changes.
static LIST_BRUSH: AtomicIsize = AtomicIsize::new(0);
static LIST_BRUSH_COLOR: AtomicU32 = AtomicU32::new(u32::MAX);
/// The owner-drawn button the pointer is over, for its hover state.
static HOT_BUTTON: AtomicIsize = AtomicIsize::new(0);
static COPIED: AtomicBool = AtomicBool::new(false);

// SAFETY: Fonts hold GDI handles, which are process-wide and only ever
// touched from the single UI thread that owns the tray/settings windows.
unsafe impl Send for Fonts {}

fn window() -> HWND {
    WINDOW.load(Ordering::Acquire) as HWND
}

/// The window, if it's open, for `IsDialogMessage` in the message loop.
pub fn dialog() -> Option<HWND> {
    let hwnd = window();
    // SAFETY: `hwnd` is non-null and owned by this UI thread.
    (!hwnd.is_null() && unsafe { IsWindowVisible(hwnd) } != 0).then_some(hwnd)
}

/// Show the settings window, creating it the first time.
pub fn open(owner: HWND) {
    let hwnd = ensure_window(owner);
    if hwnd.is_null() {
        return;
    }
    retheme(hwnd);
    reload_controls(hwnd);
    // SAFETY: `hwnd` is a valid top-level settings window owned by this thread.
    unsafe {
        if IsWindowVisible(hwnd) == 0 {
            center_near_tray(hwnd);
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
    }
}

/// Re-read state into the window if it's open. Called when another app changes
/// something, or after a registration finishes.
pub fn refresh() {
    if let Some(hwnd) = dialog() {
        reload_controls(hwnd);
    }
}

fn control(id: usize) -> HWND {
    // SAFETY: `window()` is either null (returning null) or the live settings window.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetDlgItem(window(), id as i32) }
}

fn set_text(id: usize, text: &str) {
    let h = control(id);
    if !h.is_null() {
        // SAFETY: `h` is a valid control handle and `wide(text)` is NUL-terminated.
        unsafe { SetWindowTextW(h, wide(text).as_ptr()) };
    }
}

fn combo_fill(id: usize, items: &[String], selected: i32) {
    let h = control(id);
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is a valid COMBOBOX control; don't clobber an open dropdown.
    if unsafe { SendMessageW(h, CB_GETDROPPEDSTATE, 0, 0) } != 0 {
        return;
    }
    // SAFETY: `h` is a valid COMBOBOX control and each `wide(item)` is live across its `SendMessageW`.
    unsafe {
        SendMessageW(h, CB_RESETCONTENT, 0, 0);
        for item in items {
            SendMessageW(h, CB_ADDSTRING, 0, wide(item).as_ptr() as isize);
        }
        SendMessageW(h, CB_SETCURSEL, selected as usize, 0);
    }
}

fn combo_selection(id: usize) -> i32 {
    // SAFETY: Sends `CB_GETCURSEL` to the combo control (returns -1 if invalid/empty).
    unsafe { SendMessageW(control(id), CB_GETCURSEL, 0, 0) as i32 }
}

fn enable(id: usize, on: bool) {
    let h = control(id);
    if !h.is_null() {
        // SAFETY: `h` is a valid control handle.
        unsafe { EnableWindow(h, on as i32) };
    }
}

fn show(id: usize, on: bool) {
    let h = control(id);
    if !h.is_null() {
        // SAFETY: `h` is a valid control handle.
        unsafe { ShowWindow(h, if on { SW_SHOW } else { SW_HIDE }) };
    }
}

// ---- what the status note says ----

/// Headline, detail line, and which buttons the status note offers.
#[derive(Debug, PartialEq, Eq)]
struct StatusView {
    ok: bool,
    /// The note's icon (a [`glyph`]).
    glyph: &'static str,
    headline: String,
    detail: String,
    /// Label of the primary (accent) button, if one is offered.
    action: Option<&'static str>,
    uninstall: bool,
}

/// What the driver is ready for, said once so every ready state agrees.
const READY: &str = "Ready to use.";

fn status_view(status: &RegStatus, owner_label: &str, busy: bool) -> StatusView {
    let view = |ok, glyph, headline: &str, detail: String, action, uninstall| StatusView {
        ok,
        glyph,
        headline: headline.into(),
        detail,
        action,
        uninstall,
    };
    let mut v = match status {
        RegStatus::Unavailable => view(
            false,
            glyph::WARNING,
            "Driver not included",
            "This build doesn't carry the driver files.".into(),
            None,
            false,
        ),
        RegStatus::NotRegistered => view(
            false,
            glyph::INFO,
            "Driver not installed",
            "Install it so apps can find Marquee ASIO. Windows will ask for approval.".into(),
            Some("Install"),
            false,
        ),
        RegStatus::Stale(why) => view(
            false,
            glyph::INFO,
            "Driver needs an update",
            format!("{}. Windows will ask for approval.", capitalize(why)),
            Some("Update"),
            true,
        ),
        RegStatus::UpdatePending => view(
            false,
            glyph::SYNC,
            "Update waiting",
            "Installs automatically once no app is using the driver.".into(),
            None,
            true,
        ),
        // Working, and not ours to replace: an older app overwriting a newer
        // one's driver is what this state exists to prevent.
        RegStatus::NewerInstalled { .. } => view(
            true,
            glyph::CHECK,
            "Driver installed",
            format!("{owner_label}. {READY}"),
            None,
            true,
        ),
        RegStatus::Registered => view(
            true,
            glyph::CHECK,
            "Driver installed",
            // The shared label is "Driver installed" for our own install and
            // "Installed by <app>" otherwise; only the latter adds anything here.
            if owner_label.starts_with("Installed by") {
                format!("{owner_label}. {READY}")
            } else {
                READY.into()
            },
            None,
            true,
        ),
    };
    if busy {
        v.detail = "Waiting for Windows to approve the change…".into();
    }
    v
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The last-session line, in words a user reads rather than the log's
/// shorthand, and whether it reports a failure.
fn session_line() -> (String, bool) {
    let status = std::fs::read_to_string(marquee_asio_shared::status_path())
        .ok()
        .and_then(|s| serde_json::from_str::<marquee_asio_shared::AsioStatus>(&s).ok());
    session_text(status.as_ref())
}

fn session_text(status: Option<&marquee_asio_shared::AsioStatus>) -> (String, bool) {
    const NONE_YET: &str = "No app has used the driver yet.";
    match status {
        None => (NONE_YET.into(), false),
        Some(s) if s.mode.is_empty() => (NONE_YET.into(), false),
        Some(s) if s.mode == "error" => (
            format!(
                "Last session: couldn't start audio ({})",
                s.error.as_deref().unwrap_or("unknown error")
            ),
            true,
        ),
        Some(s) => {
            let loopback = if s.mirror_active {
                " · loopback on"
            } else {
                ""
            };
            (
                format!(
                    "Last session: {:.1} kHz · {} frames · ~{:.1} ms{loopback}",
                    s.sample_rate as f32 / 1000.0,
                    s.buffer_frames,
                    s.latency_ms
                ),
                false,
            )
        }
    }
}

fn buffer_label(frames: u32) -> String {
    if frames == 0 {
        "Auto (recommended)".into()
    } else {
        format!("{frames} frames")
    }
}

/// Push everything from the shared settings and the registry into the widgets.
fn reload_controls(hwnd: HWND) {
    let app = App::get();
    let a = app.asio.get();
    let status = app.status();
    let busy = app.is_busy();
    let v = status_view(&status, &status.label_with_owner(), busy);

    // Downstream ASIO drivers. -1 (nothing selected) is a legitimate state:
    // the user hasn't chosen, or the driver they chose is no longer installed.
    let drivers = marquee_asio_admin::reg::list_downstream_drivers();
    if drivers.is_empty() {
        combo_fill(ID_DRIVER, &["No ASIO drivers found".into()], 0);
    } else {
        let sel = drivers.iter().position(|d| *d == a.output_asio_driver);
        combo_fill(ID_DRIVER, &drivers, sel.map_or(-1, |i| i as i32));
    }
    enable(ID_DRIVER, !drivers.is_empty() && !busy);
    *DRIVER_NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = drivers;

    let buffers: Vec<String> = marquee_asio_shared::BUFFER_CHOICES
        .iter()
        .map(|f| buffer_label(*f))
        .collect();
    let sel = marquee_asio_shared::BUFFER_CHOICES
        .iter()
        .position(|f| *f == a.buffer_frames)
        .unwrap_or(0);
    combo_fill(ID_BUFFER, &buffers, sel as i32);

    // The loopback renders *to* a render endpoint (a virtual cable's input), so
    // the list is output devices, not recording ones.
    let devs = marquee_asio_admin::audiodev::snapshot();
    let options = marquee_asio_admin::audiodev::mirror_options(&devs);
    let sel = if a.mirror_enabled {
        marquee_asio_admin::audiodev::index_of(&devs, &a.mirror_device_id)
    } else {
        0
    };
    combo_fill(ID_MIRROR, &options, sel);
    *MIRROR_IDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        devs.iter().map(|d| d.id.clone()).collect();

    let labels: Vec<String> = LOG_LABELS.iter().map(|s| s.to_string()).collect();
    let sel = LOG_LEVELS
        .iter()
        .position(|l| *l == a.log_level)
        .unwrap_or(2);
    combo_fill(ID_LOGLEVEL, &labels, sel as i32);

    // Settings are just saved values, so they can be chosen before the driver
    // is installed; only a registration in flight locks the window.
    for id in [ID_BUFFER, ID_MIRROR, ID_LOGLEVEL] {
        enable(id, !busy);
    }
    set_text(ID_ACTION, v.action.unwrap_or(""));
    show(ID_ACTION, v.action.is_some());
    show(ID_UNREGISTER, v.uninstall);
    enable(ID_ACTION, !busy);
    enable(ID_UNREGISTER, !busy);
    position_controls(hwnd);
    // SAFETY: `hwnd` is the live settings window.
    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
}

/// Apply a combo change and republish the driver config.
fn on_selection_changed(id: usize) {
    let app = App::get();
    match id {
        ID_DRIVER => {
            let names = DRIVER_NAMES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let name = names
                .get(combo_selection(ID_DRIVER).max(0) as usize)
                .cloned();
            drop(names);
            if let Some(name) = name {
                app.asio.set(|a| a.output_asio_driver = name.clone());
            }
        }
        ID_BUFFER => {
            let frames = marquee_asio_shared::BUFFER_CHOICES
                .get(combo_selection(ID_BUFFER).max(0) as usize)
                .copied()
                .unwrap_or(0);
            app.asio.set(|a| a.buffer_frames = frames);
        }
        ID_MIRROR => {
            // Index 0 is the fixed "Off" entry, so device i sits at i + 1.
            let sel = combo_selection(ID_MIRROR);
            let ids = MIRROR_IDS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = if sel <= 0 {
                String::new()
            } else {
                ids.get(sel as usize - 1).cloned().unwrap_or_default()
            };
            drop(ids);
            app.asio.set(|a| {
                a.mirror_enabled = !id.is_empty();
                a.mirror_device_id = id.clone();
            });
        }
        ID_LOGLEVEL => {
            let level = LOG_LEVELS
                .get(combo_selection(ID_LOGLEVEL).max(0) as usize)
                .copied()
                .unwrap_or("info");
            app.asio.set(|a| a.log_level = level.to_string());
        }
        _ => return,
    }
    // The next app to open the driver reads asio.json, so it has to reflect
    // this now.
    app.asio.flush();
    app.publish_driver_config();
    crate::faders::refresh(app);
    crate::tray::refresh_tooltip();
    // The status note and footer depend on some of these.
    // SAFETY: `window()` is either null (no-op) or the live settings window.
    unsafe { InvalidateRect(window(), std::ptr::null(), 0) };
}

fn copy_driver_name(hwnd: HWND) {
    if crate::win::set_clipboard_text(hwnd, DRIVER_NAME) {
        COPIED.store(true, Ordering::Release);
        set_text(ID_COPY, "Copied");
        // SAFETY: `hwnd` is a live window handle on the UI thread.
        unsafe { SetTimer(hwnd, TIMER_COPIED, 1600, None) };
    }
}

// ---- layout ----

/// Layout constants at 96 DPI: 12 px cards, 20 px row insets, hairlines that
/// stop short of the edge.
mod metric {
    /// Wide enough that every row's explanation fits on two lines beside its
    /// control, short enough to fit a 1080p screen at 150%.
    pub const WIDTH: i32 = 680;
    pub const MARGIN: i32 = 24;
    pub const TOP: i32 = 16;
    pub const HEADER_H: i32 = 44;
    pub const ICON: i32 = 40;
    /// Text and controls sit this far in from a card's edge.
    pub const INSET: i32 = 20;
    /// A card's heading, above its first hairline.
    pub const CARD_HEAD_H: i32 = 40;
    pub const CARD_GAP: i32 = 10;
    /// Title, up to two lines of explanation, and breathing room.
    pub const ROW_H: i32 = 58;
    /// Wide enough for device names like "CABLE Input (VB-Audio Virtual Cable)".
    pub const CONTROL_W: i32 = 260;
    pub const CONTROL_H: i32 = 32;
    pub const BUTTON_W: i32 = 104;
    pub const COPY_W: i32 = 96;
    pub const LEVEL_W: i32 = 140;
    pub const CHIP_W: i32 = 136;
    pub const CHIP_H: i32 = 30;
    pub const STATUS_H: i32 = 66;
    pub const STATUS_PAD: i32 = 18;
    pub const BADGE: i32 = 32;
    /// Card corner radius (`radius-card`).
    pub const RADIUS: i32 = 12;
}

/// One row inside a card: title and description on the left, a control (by
/// id) on the right, a hairline above.
struct Row {
    title: &'static str,
    desc: &'static str,
    rect: RECT,
}

struct Layout {
    client_w: i32,
    client_h: i32,
    icon: RECT,
    title: RECT,
    subtitle: RECT,
    status: RECT,
    /// Each card, with its heading.
    cards: Vec<(&'static str, RECT)>,
    rows: Vec<Row>,
    /// The copyable driver-name chip.
    chip: RECT,
    footer: RECT,
    /// Control id → rect.
    controls: Vec<(usize, RECT)>,
}

const ROWS_AUDIO: [(&str, &str, usize); 2] = [
    (
        "Audio interface",
        "Hardware ASIO driver to send audio to.",
        ID_DRIVER,
    ),
    (
        "Buffer size",
        "Auto follows your interface's setting. Raise it if you hear crackling.",
        ID_BUFFER,
    ),
];

/// Accumulates cards top to bottom: a heading, then rows under hairlines.
struct Cards {
    dpi: u32,
    left: i32,
    right: i32,
    y: i32,
    cards: Vec<(&'static str, RECT)>,
    rows: Vec<Row>,
}

impl Cards {
    /// Add a card of `(title, description)` rows; returns the rows' rects so
    /// the caller can place controls in them.
    fn add(&mut self, name: &'static str, specs: &[(&'static str, &'static str)]) -> Vec<RECT> {
        let s = |v| dpi_scale(v, self.dpi);
        let top = self.y;
        let mut y = top + s(metric::CARD_HEAD_H);
        let mut out = Vec::new();
        for (title, desc) in specs {
            let rect = RECT {
                left: self.left,
                top: y,
                right: self.right,
                bottom: y + s(metric::ROW_H),
            };
            self.rows.push(Row { title, desc, rect });
            out.push(rect);
            y = rect.bottom;
        }
        // A little air under the last row of each card.
        let card = RECT {
            left: self.left,
            top,
            right: self.right,
            bottom: y + s(4),
        };
        self.cards.push((name, card));
        self.y = card.bottom + s(metric::CARD_GAP);
        out
    }
}

const HIDDEN: RECT = RECT {
    left: 0,
    top: 0,
    right: 0,
    bottom: 0,
};

fn layout(dpi: u32, action: bool, uninstall: bool) -> Layout {
    use metric::*;
    let s = |v| dpi_scale(v, dpi);
    let w = s(WIDTH);
    let left = s(MARGIN);
    let right = w - s(MARGIN);
    let mut y = s(TOP);

    // Header: the app's icon, its name, and what it does.
    let icon_top = y + (s(HEADER_H) - s(ICON)) / 2;
    let icon = RECT {
        left,
        top: icon_top,
        right: left + s(ICON),
        bottom: icon_top + s(ICON),
    };
    let text_left = icon.right + s(14);
    let title = RECT {
        left: text_left,
        top: y - s(2),
        right,
        bottom: y + s(26),
    };
    let subtitle = RECT {
        left: text_left,
        top: title.bottom,
        right,
        bottom: y + s(HEADER_H),
    };
    y += s(HEADER_H) + s(14);

    let status = RECT {
        left,
        top: y,
        right,
        bottom: y + s(STATUS_H),
    };
    let mut controls = Vec::new();
    // Status buttons, right-aligned: the primary action outermost.
    let by = status.top + (s(STATUS_H) - s(CONTROL_H)) / 2;
    let mut bx = status.right - s(STATUS_PAD);
    for (id, visible) in [(ID_ACTION, action), (ID_UNREGISTER, uninstall)] {
        if visible {
            controls.push((
                id,
                RECT {
                    left: bx - s(BUTTON_W),
                    top: by,
                    right: bx,
                    bottom: by + s(CONTROL_H),
                },
            ));
            bx -= s(BUTTON_W) + s(8);
        } else {
            controls.push((id, HIDDEN));
        }
    }
    y = status.bottom + s(CARD_GAP);

    let control_rect = |row: RECT, width: i32| {
        let top = row.top + (row.bottom - row.top - s(CONTROL_H)) / 2;
        RECT {
            left: row.right - s(INSET) - s(width),
            top,
            right: row.right - s(INSET),
            bottom: top + s(CONTROL_H),
        }
    };
    let mut b = Cards {
        dpi,
        left,
        right,
        y,
        cards: Vec::new(),
        rows: Vec::new(),
    };

    let audio: Vec<_> = ROWS_AUDIO.iter().map(|(t, d, _)| (*t, *d)).collect();
    let rows = b.add("Audio", &audio);
    for (row, (_, _, id)) in rows.iter().zip(ROWS_AUDIO) {
        controls.push((id, control_rect(*row, CONTROL_W)));
    }
    let rows = b.add(
        "Loopback",
        &[(
            "Loopback to",
            "Sends a copy of the audio to another output, such as a virtual cable for capture or streaming.",
        )],
    );
    controls.push((ID_MIRROR, control_rect(rows[0], CONTROL_W)));

    // How to use it, and how to see what it did: the name to pick in an app,
    // then the driver's log.
    let rows = b.add(
        "Using Marquee ASIO",
        &[
            (
                "ASIO device",
                "Select this driver in your DAW, media player, or any ASIO-compatible app.",
            ),
            (
                "Driver log",
                "How much the driver records while audio is active.",
            ),
        ],
    );
    let copy = control_rect(rows[0], COPY_W);
    controls.push((ID_COPY, copy));
    let chip_top = rows[0].top + (rows[0].bottom - rows[0].top - s(CHIP_H)) / 2;
    let chip = RECT {
        left: copy.left - s(8) - s(CHIP_W),
        top: chip_top,
        right: copy.left - s(8),
        bottom: chip_top + s(CHIP_H),
    };
    // "Open log" sits left of a narrower log-level dropdown, in one row.
    let level = control_rect(rows[1], LEVEL_W);
    controls.push((ID_LOGLEVEL, level));
    controls.push((
        ID_OPEN_LOG,
        RECT {
            left: level.left - s(8) - s(BUTTON_W),
            right: level.left - s(8),
            ..level
        },
    ));
    let Cards { y, cards, rows, .. } = b;

    // The cards' trailing gap doubles as the space above the footer.
    let footer = RECT {
        left: left + s(4),
        top: y + s(2),
        right: right - s(4),
        bottom: y + s(20),
    };
    Layout {
        client_w: w,
        client_h: footer.bottom + s(12),
        icon,
        title,
        subtitle,
        status,
        cards,
        rows,
        chip,
        footer,
        controls,
    }
}

fn current_layout(hwnd: HWND) -> Layout {
    let app = App::get();
    let status = app.status();
    let v = status_view(&status, "", false);
    layout(dpi_for(hwnd), v.action.is_some(), v.uninstall)
}

/// Move every control to its rect, give it the current font, and size the
/// window to fit. Runs on creation, on a DPI change, and when the status note
/// swaps buttons.
fn position_controls(hwnd: HWND) {
    let dpi = dpi_for(hwnd);
    let l = current_layout(hwnd);
    // Keep replaced Fonts alive until WM_SETFONT detaches them from every child.
    let mut _old_fonts = None;
    let font = {
        let mut fonts = FONTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let need_new = !matches!(fonts.as_ref(), Some((d, _)) if *d == dpi);
        if need_new {
            _old_fonts = fonts.take();
            *fonts = Some((dpi, Fonts::new(dpi)));
        }
        fonts
            .as_ref()
            .map(|(_, f)| f.body)
            .unwrap_or(std::ptr::null_mut())
    };
    // SAFETY: `hwnd` and its child controls are live on the UI thread; `frame`
    // and `cur` are valid stack `RECT`s.
    unsafe {
        for (id, r) in &l.controls {
            let h = control(*id);
            if h.is_null() {
                continue;
            }
            SendMessageW(h, WM_SETFONT, font as usize, 0);
            let height = if COMBOS.contains(id) {
                // A dropdown's window height is its *list* height; the field
                // itself is sized by CB_SETITEMHEIGHT(-1).
                SendMessageW(
                    h,
                    CB_SETITEMHEIGHT,
                    usize::MAX,
                    ((r.bottom - r.top) - dpi_scale(8, dpi)) as isize,
                );
                dpi_scale(320, dpi)
            } else {
                r.bottom - r.top
            };
            SetWindowPos(
                h,
                std::ptr::null_mut(),
                r.left,
                r.top,
                r.right - r.left,
                height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        // Size the frame around the client area the layout wants.
        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: l.client_w,
            bottom: l.client_h,
        };
        AdjustWindowRectExForDpi(&mut frame, style, 0, ex, dpi);
        let mut cur: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut cur);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            cur.left,
            cur.top,
            frame.right - frame.left,
            frame.bottom - frame.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Centre the window on the monitor the tray icon is on.
fn center_near_tray(hwnd: HWND) {
    // SAFETY: `hwnd` is a valid window handle and `r` is a stack `RECT`.
    unsafe {
        let (ax, ay) = crate::tray::icon_anchor(crate::tray::window());
        let area = crate::win::work_area_at(ax, ay);
        let mut r: RECT = std::mem::zeroed();
        GetWindowRect(hwnd, &mut r);
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        let x = area.left + ((area.right - area.left) - w) / 2;
        let y = area.top + ((area.bottom - area.top) - h) / 2;
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            x,
            y.max(area.top),
            0,
            0,
            SWP_NOZORDER | SWP_NOACTIVATE | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
        );
    }
}

// ---- construction ----

fn ensure_window(owner: HWND) -> HWND {
    let existing = window();
    if !existing.is_null() {
        return existing;
    }
    // SAFETY: Registers `WINDOW_CLASS` once and creates the settings window owned by `owner`.
    unsafe {
        let hinstance =
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        let class = wide(WINDOW_CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class.as_ptr();
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        // MAKEINTRESOURCE(1): the icon's resource id, passed as a pointer.
        wc.hIcon = LoadIconW(hinstance, std::ptr::without_provenance::<u16>(1));
        if wc.hIcon.is_null() {
            wc.hIcon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION);
        }
        RegisterClassW(&wc);

        // Fixed size: a short form, laid out for its content. A taskbar button
        // (APPWINDOW) so it can be found again behind a full-screen app, even
        // though its owner is the hidden tray window.
        let hwnd = CreateWindowExW(
            WS_EX_APPWINDOW | WS_EX_CONTROLPARENT,
            class.as_ptr(),
            wide(APP_NAME).as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            dpi_scale(metric::WIDTH, 96),
            dpi_scale(640, 96),
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return hwnd;
        }
        WINDOW.store(hwnd as isize, Ordering::Release);
        build_controls(hwnd);
        position_controls(hwnd);
        hwnd
    }
}

fn child(parent: HWND, class: &str, text: &str, style: u32, id: usize) -> HWND {
    // SAFETY: `parent` is a valid window and `class`/`text` are NUL-terminated.
    unsafe {
        let hinstance = GetWindowLongPtrW(parent, GWLP_HINSTANCE) as _;
        CreateWindowExW(
            0 as WINDOW_EX_STYLE,
            wide(class).as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
            0,
            0,
            10,
            10,
            parent,
            id as _,
            hinstance,
            std::ptr::null(),
        )
    }
}

fn owner_drawn_button(hwnd: HWND, id: usize, label: &str) {
    let b = child(hwnd, "BUTTON", label, BS_OWNERDRAW as u32, id);
    if !b.is_null() {
        // SAFETY: `b` is a valid child button owned by `hwnd` on the UI thread.
        unsafe { SetWindowSubclass(b, Some(button_proc), 1, 0) };
    }
}

fn dropdown(hwnd: HWND, id: usize) {
    child(
        hwnd,
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
        id,
    );
}

fn build_controls(hwnd: HWND) {
    // Creation order is tab order: top to bottom, left to right, as they appear.
    owner_drawn_button(hwnd, ID_UNREGISTER, "Uninstall");
    owner_drawn_button(hwnd, ID_ACTION, "Install");
    for id in [ID_DRIVER, ID_BUFFER, ID_MIRROR] {
        dropdown(hwnd, id);
    }
    owner_drawn_button(hwnd, ID_COPY, "Copy");
    owner_drawn_button(hwnd, ID_OPEN_LOG, "Open log");
    dropdown(hwnd, ID_LOGLEVEL);
}

/// Apply the current light/dark mode to the frame and every control.
fn retheme(hwnd: HWND) {
    let p = palette();
    theme::apply_chrome(hwnd, &p, false);
    for id in COMBOS {
        theme::theme_control(control(id), "COMBOBOX", p.dark);
    }
    for id in BUTTONS {
        theme::theme_control(control(id), "BUTTON", p.dark);
    }
    // SAFETY: `hwnd` is a valid top-level settings window.
    unsafe {
        windows_sys::Win32::Graphics::Gdi::RedrawWindow(
            hwnd,
            std::ptr::null(),
            std::ptr::null_mut(),
            windows_sys::Win32::Graphics::Gdi::RDW_INVALIDATE
                | windows_sys::Win32::Graphics::Gdi::RDW_ALLCHILDREN
                | windows_sys::Win32::Graphics::Gdi::RDW_FRAME,
        );
    }
}

// ---- painting ----

/// The status note's fill and border: accent-washed while something needs
/// doing (attention state), a plain card otherwise.
fn status_surface(p: &Palette, ok: bool) -> (COLORREF, COLORREF) {
    if ok {
        (p.card, p.card_border)
    } else {
        (p.attention_fill(), p.attention_border())
    }
}

fn paint(hwnd: HWND) {
    let dpi = dpi_for(hwnd);
    let p = palette();
    let app = App::get();
    let status = app.status();
    let v = status_view(&status, &status.label_with_owner(), app.is_busy());
    let l = layout(dpi, v.action.is_some(), v.uninstall);
    let s = |x| dpi_scale(x, dpi);
    theme::double_buffered(hwnd, |dc, client| {
        let f = Fonts::new(dpi);
        let one = DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS;
        theme::fill(dc, client, p.bg);

        // Header.
        theme::app_icon(dc, l.icon.left, l.icon.top, l.icon.right - l.icon.left);
        theme::text(dc, APP_NAME, l.title, p.text, f.title, DT_LEFT | one);
        theme::text(dc, SUBTITLE, l.subtitle, p.dim, f.caption, DT_LEFT | one);

        draw_status(dc, &l, &v, dpi, &p, &f);

        let radius = s(metric::RADIUS);
        for (name, card) in &l.cards {
            theme::rounded(dc, *card, radius, p.card, Some(p.card_border));
            let top = card.top + s(13);
            theme::text(
                dc,
                name,
                RECT {
                    left: card.left + s(metric::INSET),
                    top,
                    right: card.right - s(metric::INSET),
                    bottom: top + s(22),
                },
                p.text,
                f.heading,
                DT_LEFT | one,
            );
        }
        for row in &l.rows {
            // The hairline above each row stops short of the card's edges.
            theme::fill(
                dc,
                RECT {
                    left: row.rect.left + s(metric::INSET),
                    top: row.rect.top,
                    right: row.rect.right - s(metric::INSET),
                    bottom: row.rect.top + 1,
                },
                p.divider,
            );
            draw_row(dc, row, &l, dpi, &p, &f);
        }

        // The driver's name, as a copyable chip.
        theme::pill(dc, l.chip, p.bg, Some(p.card_border));
        theme::text(dc, DRIVER_NAME, l.chip, p.text, f.mono, DT_CENTER | one);

        // Footer: what the last session did, and which build this is.
        let version = format!("Version {APP_VERSION}");
        let (vw, _) = theme::measure(dc, &version, f.caption);
        theme::text(dc, &version, l.footer, p.faint, f.caption, DT_RIGHT | one);
        let (session, failed) = session_line();
        theme::text(
            dc,
            &session,
            RECT {
                right: l.footer.right - vw - s(16),
                ..l.footer
            },
            if failed { p.critical } else { p.dim },
            f.caption,
            DT_LEFT | one,
        );
    });
}

fn draw_status(dc: HDC, l: &Layout, v: &StatusView, dpi: u32, p: &Palette, f: &Fonts) {
    let s = |x| dpi_scale(x, dpi);
    let r = l.status;
    let (fill, border) = status_surface(p, v.ok);
    theme::rounded(dc, r, s(metric::RADIUS), fill, Some(border));

    // A tinted badge carrying the state's icon.
    let tone = if v.ok { p.ok } else { p.accent };
    let mid = (r.top + r.bottom) / 2;
    let badge = s(metric::BADGE);
    let bx = r.left + s(metric::STATUS_PAD);
    theme::circle(
        dc,
        bx + badge / 2,
        mid,
        badge / 2,
        theme::mix(fill, tone, if p.dark { 44 } else { 34 }),
        None,
    );
    theme::text(
        dc,
        v.glyph,
        RECT {
            left: bx,
            top: mid - badge / 2,
            right: bx + badge + 1,
            bottom: mid + badge / 2 + 1,
        },
        tone,
        f.icons,
        DT_CENTER | DT_SINGLELINE | DT_VCENTER,
    );

    let buttons_left = l
        .controls
        .iter()
        .filter(|(id, r)| (*id == ID_ACTION || *id == ID_UNREGISTER) && r.right > r.left)
        .map(|(_, r)| r.left)
        .min()
        .unwrap_or(r.right - s(metric::STATUS_PAD));
    let left = bx + badge + s(14);
    let right = buttons_left - s(16);
    // Centre headline and detail together, whether the detail wraps or not.
    let head_h = s(20);
    let detail_h = theme::measure_wrapped(dc, &v.detail, f.caption, right - left).min(s(36));
    let top = mid - (head_h + s(2) + detail_h) / 2;
    theme::text(
        dc,
        &v.headline,
        RECT {
            left,
            top,
            right,
            bottom: top + head_h,
        },
        p.text,
        f.strong,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    theme::text(
        dc,
        &v.detail,
        RECT {
            left,
            top: top + head_h + s(2),
            right,
            bottom: top + head_h + s(2) + detail_h,
        },
        p.dim,
        f.caption,
        DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
    );
}

fn draw_row(dc: HDC, row: &Row, l: &Layout, dpi: u32, p: &Palette, f: &Fonts) {
    let s = |x| dpi_scale(x, dpi);
    let inside =
        |r: &RECT| r.top >= row.rect.top && r.bottom <= row.rect.bottom && r.right > r.left;
    // Text stops short of whatever sits on the right of the row.
    let right_edge = l
        .controls
        .iter()
        .map(|(_, r)| r)
        .chain(std::iter::once(&l.chip))
        .filter(|r| inside(r))
        .map(|r| r.left)
        .min()
        .unwrap_or(row.rect.right - s(metric::INSET))
        - s(20);
    let left = row.rect.left + s(metric::INSET);
    let title_h = s(20);
    let desc_h = theme::measure_wrapped(dc, row.desc, f.caption, right_edge - left).min(s(36));
    let top = row.rect.top + (row.rect.bottom - row.rect.top - (title_h + s(2) + desc_h)) / 2;
    theme::text(
        dc,
        row.title,
        RECT {
            left,
            top,
            right: right_edge,
            bottom: top + title_h,
        },
        p.text,
        f.body,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    theme::text(
        dc,
        row.desc,
        RECT {
            left,
            top: top + title_h + s(2),
            right: right_edge,
            bottom: top + title_h + s(2) + desc_h,
        },
        p.dim,
        f.caption,
        DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
    );
}

/// Paint an owner-drawn button as the family's pill: accent-filled for the
/// primary action, a quiet raised surface with a hairline border for the rest.
fn draw_button(dis: &DRAWITEMSTRUCT) {
    let p = palette();
    let dpi = dpi_for(dis.hwndItem);
    let id = dis.CtlID as usize;
    let primary = id == ID_ACTION;
    let pressed = dis.itemState & ODS_SELECTED != 0;
    let disabled = dis.itemState & ODS_DISABLED != 0;
    let focused = dis.itemState & ODS_FOCUS != 0 && dis.itemState & ODS_NOFOCUSRECT == 0;
    let hot = HOT_BUTTON.load(Ordering::Acquire) == dis.hwndItem as isize;
    // What the button sits on, for the corners its rounding leaves behind.
    let backdrop = if id == ID_ACTION || id == ID_UNREGISTER {
        let app = App::get();
        status_surface(&p, status_view(&app.status(), "", false).ok).0
    } else {
        p.card
    };

    let mut label = [0u16; 64];
    // SAFETY: `dis.hwndItem` is a valid control window and `label` has `label.len()` `u16`s.
    let n = unsafe { GetWindowTextW(dis.hwndItem, label.as_mut_ptr(), label.len() as i32) };
    let label = String::from_utf16_lossy(&label[..n.max(0) as usize]);
    let icon = match id {
        ID_COPY if COPIED.load(Ordering::Acquire) => Some(glyph::CHECK),
        ID_COPY => Some(glyph::COPY),
        ID_OPEN_LOG => Some(glyph::OPEN),
        _ => None,
    };

    theme::buffered_into(dis.hDC, dis.rcItem, |dc, r| {
        let s = |x| dpi_scale(x, dpi);
        theme::fill(dc, r, backdrop);
        let white = theme::rgb(255, 255, 255);
        let (face, border, text) = if primary {
            let face = if disabled {
                theme::mix(p.accent, backdrop, 150)
            } else if pressed {
                theme::mix(p.accent, backdrop, 60)
            } else if hot {
                theme::mix(p.accent, white, 36)
            } else {
                p.accent
            };
            let text = if disabled {
                theme::mix(p.on_accent, face, 110)
            } else {
                p.on_accent
            };
            (face, face, text)
        } else {
            let face = if pressed {
                p.press
            } else if hot && !disabled {
                p.button_hover
            } else {
                p.button
            };
            let text = if disabled { p.faint } else { p.text };
            (face, p.card_border, text)
        };
        theme::pill(dc, r, face, Some(border));

        let fonts = Fonts::new(dpi);
        let (tw, _) = theme::measure(dc, &label, fonts.strong);
        let iw = if icon.is_some() { s(14) + s(7) } else { 0 };
        let start = r.left + ((r.right - r.left) - (tw + iw)) / 2;
        if let Some(icon) = icon {
            theme::text(
                dc,
                icon,
                RECT {
                    left: start,
                    right: start + s(14),
                    ..r
                },
                text,
                fonts.icons_small,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER,
            );
        }
        theme::text(
            dc,
            &label,
            RECT {
                left: start + iw,
                right: r.right,
                ..r
            },
            text,
            fonts.strong,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        // Keyboard focus ring, only when Windows says focus should be visible:
        // the accent, or the text colour on the accent-filled primary.
        if focused {
            let ring = if primary { p.on_accent } else { p.accent };
            theme::outline(dc, r, (r.bottom - r.top) / 2, ring, s(2));
        }
    });
}

/// Dropdown-list colours, so an open combo matches the theme.
fn list_brush(p: &Palette) -> HBRUSH {
    let color = p.card;
    if LIST_BRUSH_COLOR.swap(color, Ordering::AcqRel) != color {
        let old = LIST_BRUSH.swap(
            // SAFETY: `CreateSolidBrush` creates a GDI brush owned by `LIST_BRUSH`.
            unsafe { CreateSolidBrush(color) } as isize,
            Ordering::AcqRel,
        );
        if old != 0 {
            // SAFETY: `old` was replaced in `LIST_BRUSH` and is no longer used.
            unsafe { DeleteObject(old as HGDIOBJ) };
        }
    }
    LIST_BRUSH.load(Ordering::Acquire) as HBRUSH
}

// ---- messages ----

/// Hover tracking for the owner-drawn buttons, which don't get a hot state.
unsafe extern "system" fn button_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            if HOT_BUTTON.swap(hwnd as isize, Ordering::AcqRel) != hwnd as isize {
                // SAFETY: `hwnd` is the subclassed button window; `tme` is a stack struct.
                unsafe {
                    InvalidateRect(hwnd, std::ptr::null(), 0);
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    TrackMouseEvent(&mut tme);
                }
            }
        }
        WM_MOUSELEAVE => {
            let _ =
                HOT_BUTTON.compare_exchange(hwnd as isize, 0, Ordering::AcqRel, Ordering::Relaxed);
            // SAFETY: `hwnd` is the subclassed button window.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
        }
        _ => {}
    }
    // SAFETY: Calls the next subclass handler in the chain.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_DRAWITEM => {
            if lparam == 0 {
                return 0;
            }
            // SAFETY: `WM_DRAWITEM` guarantees `lparam` points to a valid `DRAWITEMSTRUCT` when non-zero.
            let dis = unsafe { &*(lparam as *const DRAWITEMSTRUCT) };
            draw_button(dis);
            1
        }
        WM_CTLCOLORLISTBOX => {
            let p = palette();
            let dc = wparam as HDC;
            // SAFETY: `WM_CTLCOLORLISTBOX` passes a valid `HDC` in `wparam`.
            unsafe {
                SetTextColor(dc, p.text);
                SetBkColor(dc, p.card);
            }
            list_brush(&p) as LRESULT
        }
        WM_COMMAND => {
            let id = wparam & 0xFFFF;
            let code = ((wparam >> 16) & 0xFFFF) as u32;
            match (id, code) {
                (ID_ACTION, _) => {
                    crate::actions::run_registration(crate::tray::window(), true);
                    reload_controls(hwnd);
                }
                (ID_UNREGISTER, _) => {
                    crate::actions::run_registration(crate::tray::window(), false);
                    reload_controls(hwnd);
                }
                (ID_COPY, _) => copy_driver_name(hwnd),
                (ID_OPEN_LOG, _) => crate::actions::open_driver_log(),
                // Esc, via IsDialogMessage.
                (i, _) if i == IDCANCEL as usize => {
                    // SAFETY: `hwnd` is the settings window.
                    unsafe { ShowWindow(hwnd, SW_HIDE) };
                }
                (_, c) if c == CBN_SELCHANGE => on_selection_changed(id),
                _ => {}
            }
            0
        }
        WM_TIMER if wparam == TIMER_COPIED => {
            // SAFETY: `hwnd` is the settings window.
            unsafe { KillTimer(hwnd, TIMER_COPIED) };
            COPIED.store(false, Ordering::Release);
            set_text(ID_COPY, "Copy");
            0
        }
        // Moved to a monitor with a different scale: take the size Windows
        // suggests, then lay everything out again at the new DPI.
        WM_DPICHANGED => {
            if lparam == 0 {
                return 0;
            }
            // SAFETY: `WM_DPICHANGED` guarantees `lparam` points to a valid `RECT` when non-zero.
            let r = unsafe { &*(lparam as *const RECT) };
            // SAFETY: `hwnd` is the settings window.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            position_controls(hwnd);
            // SAFETY: `hwnd` is the settings window.
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
            0
        }
        // Light/dark changed.
        WM_SETTINGCHANGE => {
            retheme(hwnd);
            // SAFETY: Forwards message parameters unchanged to `DefWindowProcW`.
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        // Closing is hiding: the tray keeps running, and reopening is instant.
        WM_CLOSE => {
            // SAFETY: `hwnd` is the settings window.
            unsafe { ShowWindow(hwnd, SW_HIDE) };
            0
        }
        // SAFETY: Forwards message parameters unchanged to `DefWindowProcW`.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Tear the window down at exit, so the class can be unregistered cleanly.
pub fn destroy() {
    let hwnd = window();
    if !hwnd.is_null() {
        // SAFETY: `hwnd` is non-null and destroyed once on exit.
        unsafe { DestroyWindow(hwnd) };
        WINDOW.store(0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_labels_name_the_auto_case() {
        // "0 frames" would read as "no buffer", which is not what it means.
        assert_eq!(buffer_label(0), "Auto (recommended)");
        assert_eq!(buffer_label(256), "256 frames");
    }

    #[test]
    fn log_levels_match_the_driver_and_default_to_info() {
        assert_eq!(LOG_LEVELS, &["off", "error", "info", "debug"]);
        assert_eq!(LOG_LABELS.len(), LOG_LEVELS.len());
        assert_eq!(
            LOG_LEVELS[2],
            marquee_asio_shared::AsioSettings::default().log_level
        );
    }

    #[test]
    fn the_chip_names_the_registered_driver() {
        // What the user copies has to be exactly what apps list.
        assert_eq!(DRIVER_NAME, "Marquee ASIO");
    }

    #[test]
    fn status_card_offers_the_right_buttons() {
        let v = status_view(&RegStatus::NotRegistered, "", false);
        assert_eq!(
            (v.ok, v.action, v.uninstall),
            (false, Some("Install"), false)
        );
        assert_eq!(
            v.detail,
            "Install it so apps can find Marquee ASIO. Windows will ask for approval."
        );
        let v = status_view(
            &RegStatus::Stale("registered to a different folder".into()),
            "",
            false,
        );
        assert_eq!((v.action, v.uninstall), (Some("Update"), true));
        assert!(v.detail.starts_with("Registered to a different folder."));
        // Automatic updates need nothing from the user.
        let v = status_view(&RegStatus::UpdatePending, "", false);
        assert_eq!((v.action, v.uninstall), (None, true));
        assert_eq!(
            v.detail,
            "Installs automatically once no app is using the driver."
        );
        let newer = RegStatus::NewerInstalled {
            app: "Example App".into(),
            version: "2026.11.15.1".into(),
        };
        let v = status_view(&newer, &newer.label(), false);
        assert!(v.ok && v.action.is_none() && v.uninstall);
        assert_eq!(
            v.detail,
            "Newer driver installed by Example App 2026.11.15.1. Ready to use."
        );
        let v = status_view(&RegStatus::Registered, "Installed by Example App", false);
        assert!(v.ok && v.detail.starts_with("Installed by Example App"));
        let v = status_view(&RegStatus::Registered, "Driver installed", false);
        assert_eq!(v.detail, "Ready to use.");
        assert!(status_view(&RegStatus::Registered, "", true)
            .detail
            .contains("approve"));
    }

    #[test]
    fn status_icons_follow_the_state() {
        let g = |s: &RegStatus| status_view(s, "", false).glyph;
        assert_eq!(g(&RegStatus::Registered), glyph::CHECK);
        assert_eq!(g(&RegStatus::NotRegistered), glyph::INFO);
        assert_eq!(g(&RegStatus::UpdatePending), glyph::SYNC);
        assert_eq!(g(&RegStatus::Unavailable), glyph::WARNING);
    }

    #[test]
    fn nothing_the_user_reads_assumes_a_game() {
        // Marquee ASIO serves any ASIO host: a DAW, a player, a game.
        let mut texts: Vec<String> = vec![SUBTITLE.into()];
        for st in [
            RegStatus::Unavailable,
            RegStatus::NotRegistered,
            RegStatus::Stale("x".into()),
            RegStatus::UpdatePending,
            RegStatus::Registered,
        ] {
            let v = status_view(&st, "", false);
            texts.push(v.headline);
            texts.push(v.detail);
        }
        let l = layout(96, true, true);
        texts.extend(l.cards.iter().map(|(n, _)| n.to_string()));
        for row in &l.rows {
            texts.push(row.title.into());
            texts.push(row.desc.into());
        }
        texts.push(session_text(None).0);
        for t in &texts {
            let t = t.to_lowercase();
            for word in ["game", "spice", "iidx", "sdvx", "pop'n", "obs", "launcher"] {
                assert!(!t.contains(word), "{t:?} mentions {word}");
            }
        }
    }

    #[test]
    fn session_line_reads_as_words() {
        assert_eq!(
            session_text(None),
            ("No app has used the driver yet.".into(), false)
        );
        let mut s = marquee_asio_shared::AsioStatus {
            mode: "error".into(),
            error: Some("no interface".into()),
            ..Default::default()
        };
        assert_eq!(
            session_text(Some(&s)),
            (
                "Last session: couldn't start audio (no interface)".into(),
                true
            )
        );
        s.mode = "exclusive".into();
        s.sample_rate = 48_000;
        s.buffer_frames = 256;
        s.latency_ms = 5.33;
        s.mirror_active = true;
        assert_eq!(
            session_text(Some(&s)).0,
            "Last session: 48.0 kHz · 256 frames · ~5.3 ms · loopback on"
        );
    }

    fn overlaps(a: &RECT, b: &RECT) -> bool {
        a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
    }

    #[test]
    fn layout_fits_and_nothing_overlaps() {
        for dpi in [96, 120, 144, 192] {
            for (action, uninstall) in [(true, false), (true, true), (false, true)] {
                let l = layout(dpi, action, uninstall);
                let visible: Vec<_> = l
                    .controls
                    .iter()
                    .filter(|(_, r)| r.right > r.left)
                    .collect();
                for (id, r) in &visible {
                    assert!(
                        r.right <= l.client_w && r.bottom <= l.client_h,
                        "{id} off-window"
                    );
                    assert!(!overlaps(r, &l.chip), "{id} overlaps the chip at {dpi}");
                    for (other, o) in &visible {
                        assert!(
                            id == other || !overlaps(r, o),
                            "{id} overlaps {other} at {dpi}"
                        );
                    }
                    // Every control sits inside the status note or a card,
                    // clear of the card's rounded corners.
                    let host = std::iter::once(&l.status)
                        .chain(l.cards.iter().map(|(_, c)| c))
                        .find(|c| overlaps(c, r))
                        .unwrap_or_else(|| panic!("{id} outside every card at {dpi}"));
                    assert!(
                        r.left >= host.left + dpi_scale(12, dpi)
                            && r.right <= host.right - dpi_scale(12, dpi)
                    );
                    assert!(r.top >= host.top && r.bottom <= host.bottom);
                }
                for (i, (_, a)) in l.cards.iter().enumerate() {
                    assert!(!overlaps(a, &l.status));
                    for (_, b) in &l.cards[i + 1..] {
                        assert!(!overlaps(a, b), "cards overlap at {dpi}");
                    }
                }
                // Each row, hairline included, lies in a card below its heading.
                for row in &l.rows {
                    let (_, card) = l
                        .cards
                        .iter()
                        .find(|(_, c)| overlaps(c, &row.rect))
                        .expect("row outside every card");
                    assert!(row.rect.top >= card.top + dpi_scale(metric::CARD_HEAD_H, dpi));
                    assert!(row.rect.bottom <= card.bottom);
                }
                assert!(l.footer.top >= l.cards.last().unwrap().1.bottom);
                assert!(l.footer.bottom < l.client_h);
                assert!(l.subtitle.bottom <= l.status.top);
                // The chip holds the driver's name in the mono font, with room.
                assert!(l.chip.right - l.chip.left >= dpi_scale(120, dpi));
            }
        }
    }

    #[test]
    fn the_window_fits_a_1080p_screen_at_150_percent() {
        // 1080 px at 150% is 720 logical px: 672 above a 48 px taskbar, ~640
        // under the title bar.
        let l = layout(96, true, true);
        assert!(l.client_h <= 640, "client height {}", l.client_h);
    }

    #[test]
    fn explanations_have_room_for_two_lines() {
        // The narrowest text column (beside the widest control) still fits
        // about 45 characters a line in the 13 px face.
        let l = layout(96, true, true);
        let narrowest = l
            .rows
            .iter()
            .map(|row| {
                l.controls
                    .iter()
                    .map(|(_, r)| r)
                    .chain(std::iter::once(&l.chip))
                    .filter(|r| r.top >= row.rect.top && r.bottom <= row.rect.bottom)
                    .map(|r| r.left)
                    .min()
                    .unwrap()
                    - row.rect.left
            })
            .min()
            .unwrap();
        assert!(narrowest >= 320, "{narrowest}");
    }
}
