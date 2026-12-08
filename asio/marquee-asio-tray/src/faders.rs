//! The two-fader popup that appears above the tray icon.
//!
//! Output and loopback are separate levels — one is what you hear through the
//! audio interface, the other is the copy sent to the loopback device (a
//! virtual cable for capture or streaming, say) — so they get one fader each
//! rather than a fader and a balance control.
//!
//! # Why it's custom-drawn
//!
//! A trackbar common control is horizontal-first, has no notion of a unity mark
//! at 100% on a 0–200 scale, and can't be styled to match. A track, a fill and
//! a thumb are less code than fighting it. The look is the Marquee family's:
//! the app's surfaces and sky-teal accent, a framed mixer card, and a boost
//! zone above unity that warms towards the top.
//!
//! # Dismissal
//!
//! The window takes activation, so losing it is the dismissal signal — the same
//! way the volume flyout and every other tray popup behaves. That means it must
//! *not* use `WS_EX_NOACTIVATE`, which would leave it stuck on screen with no
//! way to know the user had clicked away.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicIsize, Ordering};

use marquee_asio_admin::reg::RegStatus;
use windows_sys::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    InvalidateRect, DT_CENTER, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE, DT_VCENTER, HDC,
};
use windows_sys::Win32::UI::Controls::WM_MOUSELEAVE;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_END,
    VK_ESCAPE, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_TAB, VK_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, LoadCursorW, RegisterClassW, SetCursor,
    SetWindowPos, ShowWindow, HWND_TOPMOST, IDC_ARROW, IDC_HAND, SWP_NOACTIVATE, SW_HIDE, SW_SHOW,
    WA_INACTIVE, WM_ACTIVATE, WM_CAPTURECHANGED, WM_CREATE, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_SETCURSOR, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::app::{App, APP_NAME};
use crate::theme::{self, glyph, palette, Fonts, Palette};
use crate::win::{clamp_to, dpi_for, dpi_scale, lparam_point, wide, work_area_at};

const WINDOW_CLASS: &str = "MarqueeAsioFaders";

/// Layout at 96 DPI; everything is scaled from these.
mod metric {
    pub const PAD: i32 = 16;
    pub const WIDTH: i32 = 272;
    pub const HEADER_H: i32 = 32;
    pub const ICON: i32 = 20;
    /// The status pill under the header.
    pub const STATUS_H: i32 = 30;
    pub const GAP: i32 = 12;
    /// The mixer card's padding above the labels and below the captions.
    pub const CARD_TOP: i32 = 14;
    pub const CARD_BOTTOM: i32 = 12;
    pub const RADIUS: i32 = 12;
    pub const LABEL_H: i32 = 20;
    pub const TRACK_H: i32 = 168;
    pub const VALUE_H: i32 = 26;
    pub const CAPTION_H: i32 = 18;
    pub const COL_W: i32 = 84;
    pub const COL_GAP: i32 = 28;
    pub const TRACK_W: i32 = 6;
    pub const THUMB_R: i32 = 10;
    pub const TICK_LEN: i32 = 6;
    /// Unity marks sit clear of the thumb on both sides: across the track they
    /// would vanish under the thumb at exactly 100%, which is where the fader
    /// starts and where the mark matters most.
    pub const TICK_GAP: i32 = THUMB_R + 3;
    pub const GEAR: i32 = 32;
}

/// Wheel and key steps, in percent.
const WHEEL_STEP: i32 = 2;
const KEY_STEP: i32 = 1;
const PAGE_STEP: i32 = 10;
/// A drag this close to unity lands on it: 100% is the level people are
/// looking for, and hitting it to the pixel on a 0–200 fader is fiddly.
const SNAP: i32 = 3;

/// The popup window, or 0 when it hasn't been created yet. `HWND` is a raw
/// pointer and not `Send`, but everything here runs on the UI thread; the
/// atomic is just a home for it that a `static` will accept.
static POPUP: AtomicIsize = AtomicIsize::new(0);
/// Which track the mouse is dragging: 1 output, 0 loopback, -1 none.
static DRAG: AtomicI32 = AtomicI32::new(-1);
/// Which track the keyboard is on: 1 output, 0 loopback.
static FOCUS: AtomicI32 = AtomicI32::new(1);
/// Show the focus ring only once the keyboard is in use, like Windows does.
static KEYBOARD: AtomicBool = AtomicBool::new(false);
/// What the pointer is over, as a [`Hit`] code (0 = nothing).
static HOVER: AtomicI32 = AtomicI32::new(0);

fn popup() -> HWND {
    POPUP.load(Ordering::Acquire) as HWND
}

/// Show the popup if hidden, hide it if visible.
pub fn toggle(owner: HWND) {
    let hwnd = popup();
    if !hwnd.is_null()
        // SAFETY: `hwnd` is non-null and owned by the tray UI thread.
        && unsafe { windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible(hwnd) } != 0
    {
        hide();
    } else {
        show(owner);
    }
}

pub fn hide() {
    let hwnd = popup();
    if !hwnd.is_null() {
        // SAFETY: `hwnd` is a valid popup window on the UI thread.
        unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

/// Position the popup by the tray icon and show it.
pub fn show(owner: HWND) {
    let hwnd = ensure_window(owner);
    if hwnd.is_null() {
        return;
    }
    // SAFETY: `hwnd` was created by `ensure_window` and is live on the UI thread.
    unsafe {
        // The theme may have changed since the last time it was open.
        ROUNDED.store(
            theme::apply_chrome(hwnd, &palette(), true),
            Ordering::Release,
        );
        KEYBOARD.store(false, Ordering::Release);
        HOVER.store(0, Ordering::Release);

        let dpi = dpi_for(hwnd);
        let (w, h) = window_size(dpi);
        let (ax, ay) = crate::tray::icon_anchor(owner);

        // Sit above the icon and centred on it, then clamp into the work area.
        // That last step is what makes a left, right or top taskbar work: the
        // anchor moves, and the popup follows it onto the visible screen
        // instead of off the edge.
        let gap = dpi_scale(12, dpi);
        let area = work_area_at(ax, ay);
        let (x, y) = clamp_to(area, ax - w / 2, ay - h - gap, w, h);

        SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE);
        ShowWindow(hwnd, SW_SHOW);
        // Take the foreground explicitly: shown from a tray callback, the popup
        // doesn't get activation on its own, and without it the click-away
        // dismissal below never fires.
        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, std::ptr::null(), 0);
    }
}

/// Whether DWM rounded (and bordered) the window. Windows 10 doesn't, and then
/// the popup draws its own 1px border so it doesn't bleed into the desktop.
static ROUNDED: AtomicBool = AtomicBool::new(false);

/// Repaint with values changed elsewhere (the launcher moved a fader).
pub fn refresh(_app: &App) {
    let hwnd = popup();
    if !hwnd.is_null() {
        // SAFETY: `hwnd` is a valid popup window handle.
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    }
}

fn card_h() -> i32 {
    use metric::*;
    CARD_TOP + LABEL_H + TRACK_H + 6 + VALUE_H + CAPTION_H + CARD_BOTTOM
}

fn window_size(dpi: u32) -> (i32, i32) {
    use metric::*;
    let h = PAD + HEADER_H + 4 + STATUS_H + GAP + card_h() + PAD;
    (dpi_scale(WIDTH, dpi), dpi_scale(h, dpi))
}

// ---- layout ----

/// Every interactive or painted region, computed once per paint/hit-test from
/// the client rect so the two can never disagree.
struct Layout {
    icon: RECT,
    title: RECT,
    gear: RECT,
    status: RECT,
    /// The framed mixer surface the two faders sit on.
    card: RECT,
    /// Per column (output, loopback): the whole column (focus ring), label,
    /// track (the slider's full travel, thumb centre from top to bottom),
    /// value and caption.
    cols: [Column; 2],
}

struct Column {
    area: RECT,
    label: RECT,
    track: RECT,
    value: RECT,
    caption: RECT,
}

fn layout(client: RECT, dpi: u32) -> Layout {
    use metric::*;
    let s = |v| dpi_scale(v, dpi);
    let pad = s(PAD);
    let header_top = client.top + pad;
    let gear = RECT {
        left: client.right - pad - s(GEAR) + s(6),
        top: header_top,
        right: client.right - pad + s(6),
        bottom: header_top + s(GEAR),
    };
    let icon_top = header_top + (s(HEADER_H) - s(ICON)) / 2;
    let icon = RECT {
        left: client.left + pad,
        top: icon_top,
        right: client.left + pad + s(ICON),
        bottom: icon_top + s(ICON),
    };
    let title = RECT {
        left: icon.right + s(10),
        top: header_top,
        right: gear.left - s(4),
        bottom: header_top + s(HEADER_H),
    };
    let status = RECT {
        left: client.left + pad,
        top: title.bottom + s(4),
        right: client.right - pad,
        bottom: title.bottom + s(4) + s(STATUS_H),
    };
    let card_top = status.bottom + s(GAP);
    let col_w = s(COL_W);
    let group = col_w * 2 + s(COL_GAP);
    let first = client.left + ((client.right - client.left) - group) / 2;
    let top = card_top + s(CARD_TOP);
    let column = |i: i32| {
        let left = first + i * (col_w + s(COL_GAP));
        let right = left + col_w;
        let label = RECT {
            left,
            top,
            right,
            bottom: top + s(LABEL_H),
        };
        let cx = (left + right) / 2;
        let tw = s(TRACK_W).max(2);
        let track = RECT {
            left: cx - tw / 2,
            top: label.bottom + s(THUMB_R),
            right: cx - tw / 2 + tw,
            bottom: label.bottom + s(TRACK_H) - s(THUMB_R),
        };
        let value = RECT {
            left,
            top: label.bottom + s(TRACK_H) + s(6),
            right,
            bottom: label.bottom + s(TRACK_H + 6 + VALUE_H),
        };
        let caption = RECT {
            left: left - s(COL_GAP) / 2,
            top: value.bottom,
            right: right + s(COL_GAP) / 2,
            bottom: value.bottom + s(CAPTION_H),
        };
        Column {
            area: RECT {
                left: left - s(4),
                top: top - s(6),
                right: right + s(4),
                bottom: caption.bottom + s(4),
            },
            label,
            track,
            value,
            caption,
        }
    };
    let cols = [column(0), column(1)];
    let card = RECT {
        left: client.left + pad,
        top: card_top,
        right: client.right - pad,
        bottom: cols[0].caption.bottom + s(CARD_BOTTOM),
    };
    Layout {
        icon,
        title,
        gear,
        status,
        card,
        cols,
    }
}

/// Column index for a track: output is the left one.
fn col(output: bool) -> usize {
    if output {
        0
    } else {
        1
    }
}

/// Percentage for a pointer at `y` within a track. Inverted: the top of the
/// travel is the maximum.
fn percent_at(track: RECT, y: i32) -> i32 {
    let h = (track.bottom - track.top).max(1);
    let from_bottom = (track.bottom - y).clamp(0, h);
    let max = marquee_asio_shared::volume::MAX_PERCENT as i32;
    (from_bottom * max + h / 2) / h
}

/// y of the thumb centre for a percentage.
fn y_for_percent(track: RECT, percent: u32) -> i32 {
    let h = track.bottom - track.top;
    let max = marquee_asio_shared::volume::MAX_PERCENT as i32;
    track.bottom - (percent as i32).clamp(0, max) * h / max
}

fn snap(percent: i32) -> i32 {
    if (percent - 100).abs() <= SNAP {
        100
    } else {
        percent
    }
}

fn contains(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Gear = 1,
    Status = 2,
    Track0 = 3,
    Track1 = 4,
    Setup = 5,
}

fn hit(l: &Layout, dpi: u32, x: i32, y: i32, st: &Status, loop_live: bool) -> Option<Hit> {
    if contains(l.gear, x, y) {
        return Some(Hit::Gear);
    }
    if st.actionable && contains(l.status, x, y) {
        return Some(Hit::Status);
    }
    if !loop_live && contains(l.cols[1].caption, x, y) {
        return Some(Hit::Setup);
    }
    // A generous grab area: the whole column width and the thumb's overhang,
    // so the fader never demands pixel accuracy.
    let margin = dpi_scale(metric::THUMB_R, dpi);
    for (i, c) in l.cols.iter().enumerate() {
        let grab = RECT {
            left: c.label.left,
            top: c.track.top - margin,
            right: c.label.right,
            bottom: c.track.bottom + margin,
        };
        if contains(grab, x, y) {
            return Some(if i == 0 { Hit::Track0 } else { Hit::Track1 });
        }
    }
    None
}

// ---- state shown ----

/// The one-line status under the title: the reason the faders won't do
/// anything, or where the audio is going.
struct Status {
    text: String,
    ok: bool,
    /// Clicking it opens the settings window, where the problem is fixed.
    actionable: bool,
}

fn status_of(a: &marquee_asio_shared::AsioSettings, reg: &RegStatus) -> Status {
    let problem = |text: &str| Status {
        text: text.into(),
        ok: false,
        actionable: true,
    };
    match reg {
        RegStatus::Unavailable => Status {
            text: "Driver not included in this build".into(),
            ok: false,
            actionable: false,
        },
        RegStatus::NotRegistered => problem("Driver not installed"),
        RegStatus::Stale(_) => problem("Driver needs an update"),
        RegStatus::UpdatePending => Status {
            text: "Update installs when idle".into(),
            ok: false,
            actionable: false,
        },
        // A newer build's driver works just the same; the settings window
        // says whose it is.
        RegStatus::Registered | RegStatus::NewerInstalled { .. }
            if a.output_asio_driver.is_empty() =>
        {
            problem("Choose your audio interface")
        }
        RegStatus::Registered | RegStatus::NewerInstalled { .. } => Status {
            text: a.output_asio_driver.clone(),
            ok: true,
            actionable: false,
        },
    }
}

/// Whether the loopback fader is live. With no mirror device there is nothing
/// for that level to apply to, so it's shown disabled rather than pretending.
fn loopback_live() -> bool {
    let a = App::get().asio.get();
    a.mirror_enabled && !a.mirror_device_id.is_empty()
}

fn set_track(output: bool, percent: i32) {
    if !output && !loopback_live() {
        return;
    }
    App::get().set_volume(output, percent);
    crate::tray::refresh_tooltip();
    let hwnd = popup();
    if !hwnd.is_null() {
        // SAFETY: `hwnd` is a valid popup window handle.
        unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    }
}

fn nudge(output: bool, delta: i32) {
    let a = App::get().asio.get();
    let cur = if output {
        a.output_volume
    } else {
        a.loopback_volume
    } as i32;
    // Stepping across unity stops on it once, for the same reason as SNAP.
    let next = cur + delta;
    let crossed = (cur < 100 && next > 100) || (cur > 100 && next < 100);
    set_track(output, if crossed { 100 } else { next });
}

fn accumulate_wheel_delta(accum: &mut i32, delta: i32) -> i32 {
    *accum += delta;
    let steps = *accum / 120;
    *accum -= steps * 120;
    steps
}

fn open_settings() {
    hide();
    crate::settings_window::open(crate::tray::window());
}

fn ensure_window(owner: HWND) -> HWND {
    let existing = popup();
    if !existing.is_null() {
        return existing;
    }
    // SAFETY: Registers `WINDOW_CLASS` once and creates the popup owned by `owner`.
    unsafe {
        let hinstance =
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        let class = wide(WINDOW_CLASS);
        let mut wc: WNDCLASSW = std::mem::zeroed();
        wc.lpfnWndProc = Some(wndproc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class.as_ptr();
        // Without CS_DBLCLKS the window never receives WM_LBUTTONDBLCLK at all
        // — the second click arrives as another WM_LBUTTONDOWN — and the
        // double-click-to-unity gesture silently does nothing.
        wc.style = windows_sys::Win32::UI::WindowsAndMessaging::CS_DBLCLKS;
        wc.hCursor = LoadCursorW(std::ptr::null_mut(), IDC_ARROW);
        // Registering twice is harmless (the second fails), but only the first
        // call matters and the window is only created once anyway.
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            // No taskbar button, always on top. Deliberately not
            // WS_EX_NOACTIVATE — see the module note on dismissal.
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            class.as_ptr(),
            wide(&format!("{APP_NAME} volume")).as_ptr(),
            WS_POPUP,
            0,
            0,
            10,
            10,
            owner,
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        POPUP.store(hwnd as isize, Ordering::Release);
        hwnd
    }
}

// ---- painting ----

fn paint(hwnd: HWND) {
    let dpi = dpi_for(hwnd);
    let p = palette();
    let app = App::get();
    let a = app.asio.get();
    let st = status_of(&a, &app.status());
    let loop_live = loopback_live();
    theme::double_buffered(hwnd, |dc, client| {
        let f = Fonts::new(dpi);
        let l = layout(client, dpi);
        let s = |v| dpi_scale(v, dpi);
        let hover = HOVER.load(Ordering::Acquire);

        theme::fill(dc, client, p.bg);
        if !ROUNDED.load(Ordering::Acquire) {
            draw_border(dc, client, p.card_border);
        }

        // Header: icon, name, and the way to the settings window.
        theme::app_icon(dc, l.icon.left, l.icon.top, l.icon.right - l.icon.left);
        theme::text(
            dc,
            APP_NAME,
            l.title,
            p.text,
            f.strong,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER,
        );
        let gear_hot = hover == Hit::Gear as i32;
        if gear_hot {
            let cx = (l.gear.left + l.gear.right) / 2;
            let cy = (l.gear.top + l.gear.bottom) / 2;
            theme::circle(dc, cx, cy, (l.gear.right - l.gear.left) / 2, p.hover, None);
        }
        theme::text(
            dc,
            glyph::SETTINGS,
            l.gear,
            if gear_hot { p.text } else { p.dim },
            f.icons,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
        );

        draw_status(dc, &l, dpi, &p, &f, &st, hover == Hit::Status as i32);

        // The mixer: both faders on one framed surface.
        theme::rounded(dc, l.card, s(metric::RADIUS), p.card, Some(p.card_border));
        let focus = FOCUS.load(Ordering::Acquire);
        for output in [true, false] {
            let c = &l.cols[col(output)];
            let enabled = output || loop_live;
            let percent = if output {
                a.output_volume
            } else {
                a.loopback_volume
            };
            let hovered = hover == if output { Hit::Track0 } else { Hit::Track1 } as i32;
            let dragging = DRAG.load(Ordering::Acquire) == output as i32;
            draw_column(
                dc, c, dpi, &p, &f, output, enabled, percent, hovered, dragging,
            );
            if KEYBOARD.load(Ordering::Acquire) && focus == output as i32 {
                theme::outline(dc, c.area, s(8), p.accent, s(2));
            }
        }
        if !loop_live {
            let c = &l.cols[1];
            let hovered = hover == Hit::Setup as i32;
            theme::text(
                dc,
                "Set up loopback",
                c.caption,
                if hovered { p.text } else { p.accent },
                f.caption,
                DT_CENTER | DT_SINGLELINE | DT_VCENTER,
            );
        }
    });
}

fn draw_border(dc: HDC, r: RECT, color: COLORREF) {
    for edge in [
        RECT {
            bottom: r.top + 1,
            ..r
        },
        RECT {
            top: r.bottom - 1,
            ..r
        },
        RECT {
            right: r.left + 1,
            ..r
        },
        RECT {
            left: r.right - 1,
            ..r
        },
    ] {
        theme::fill(dc, edge, color);
    }
}

/// The status pill: a dot for the state, what it means, and a chevron when a
/// click on it leads to the fix.
fn draw_status(dc: HDC, l: &Layout, dpi: u32, p: &Palette, f: &Fonts, st: &Status, hovered: bool) {
    let s = |v| dpi_scale(v, dpi);
    let r = l.status;
    let face = if hovered { p.hover } else { p.card };
    theme::pill(dc, r, face, Some(p.card_border));
    let cy = (r.top + r.bottom) / 2;
    let dot = if st.ok { p.ok } else { p.caution };
    // A soft halo around the dot, so the state reads at a glance.
    theme::circle(
        dc,
        r.left + s(15),
        cy,
        s(6),
        theme::mix(face, dot, 60),
        None,
    );
    theme::circle(dc, r.left + s(15), cy, s(3), dot, None);
    let text_right = if st.actionable {
        r.right - s(28)
    } else {
        r.right - s(14)
    };
    theme::text(
        dc,
        &st.text,
        RECT {
            left: r.left + s(28),
            right: text_right,
            ..r
        },
        if st.ok { p.dim } else { p.text },
        f.caption,
        DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
    );
    if st.actionable {
        theme::text(
            dc,
            glyph::CHEVRON,
            RECT {
                left: text_right,
                right: r.right - s(8),
                ..r
            },
            if hovered { p.text } else { p.dim },
            f.icons_small,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_column(
    dc: HDC,
    c: &Column,
    dpi: u32,
    p: &Palette,
    f: &Fonts,
    output: bool,
    enabled: bool,
    percent: u32,
    hovered: bool,
    dragging: bool,
) {
    let s = |v| dpi_scale(v, dpi);
    let t = c.track;
    let cx = (t.left + t.right) / 2;
    let radius = (t.right - t.left) / 2;
    // The track runs a thumb-radius past each end of the travel, so the thumb
    // at 0% or 200% still sits on it.
    let groove = RECT {
        top: t.top - s(metric::THUMB_R) / 2,
        bottom: t.bottom + s(metric::THUMB_R) / 2,
        ..t
    };
    let uy = y_for_percent(t, 100);

    theme::text(
        dc,
        if output { "Output" } else { "Loopback" },
        c.label,
        if enabled { p.dim } else { p.faint },
        f.caption,
        DT_CENTER | DT_SINGLELINE | DT_VCENTER,
    );
    let track = if enabled {
        p.track
    } else {
        theme::mix(p.track, p.card, 128)
    };
    theme::rounded(dc, groove, radius, track, None);
    if enabled {
        // The headroom above unity, faintly warm even when unused: it says
        // where "louder than the source" begins.
        theme::rounded_gradient(
            dc,
            RECT {
                bottom: uy,
                ..groove
            },
            radius,
            theme::mix(p.track, p.boost, 70),
            p.track,
        );
    }

    // Unity marks, both sides. On a 0-200 scale 100% is the middle, not the
    // top; without a mark nothing says where "unchanged" is.
    let tick = theme::mix(p.dim, p.card, 100);
    let gap = s(metric::TICK_GAP);
    let len = s(metric::TICK_LEN);
    for (left, right) in [(cx - gap - len, cx - gap), (cx + gap, cx + gap + len)] {
        theme::fill(
            dc,
            RECT {
                left,
                top: uy,
                right,
                bottom: uy + s(1).max(1),
            },
            tick,
        );
    }

    if enabled {
        let y = y_for_percent(t, percent);
        let base = RECT {
            top: y.max(uy),
            bottom: groove.bottom,
            ..groove
        };
        theme::rounded(dc, base, radius, p.accent, None);
        if percent > 100 {
            // Boost: louder than the source, and able to clip. The fill warms
            // from the accent at unity to the boost colour at the thumb.
            theme::rounded_gradient(
                dc,
                RECT {
                    top: y,
                    bottom: uy + radius,
                    ..groove
                },
                radius,
                p.boost,
                theme::mix(p.accent, p.boost, 150),
            );
        }

        // The thumb: a raised disc with a coloured core that grows on hover
        // and settles while held, over a soft shadow.
        let outer = s(metric::THUMB_R);
        let shadow = theme::mix(p.card, theme::rgb(0, 0, 0), if p.dark { 110 } else { 40 });
        theme::circle(dc, cx, y + s(1), outer + 1, shadow, None);
        theme::circle(dc, cx, y, outer, p.thumb, Some(p.card_border));
        let core = if dragging {
            s(4)
        } else if hovered {
            s(6)
        } else {
            s(5)
        };
        let core_color = if percent > 100 { p.boost } else { p.accent };
        theme::circle(dc, cx, y, core, core_color, None);
    }

    let (value, color) = if !enabled {
        ("Off".to_string(), p.faint)
    } else if percent > 100 {
        (format!("{percent}%"), p.boost)
    } else {
        (format!("{percent}%"), p.text)
    };
    theme::text(
        dc,
        &value,
        c.value,
        color,
        f.value,
        DT_CENTER | DT_SINGLELINE | DT_VCENTER,
    );
    if enabled && percent > 100 {
        theme::text(
            dc,
            "Boost",
            c.caption,
            p.boost,
            f.caption,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER,
        );
    }
}

// ---- input ----

fn current_hit(hwnd: HWND, x: i32, y: i32) -> Option<Hit> {
    // SAFETY: `RECT` is a POD struct; `client` is valid for `GetClientRect`.
    let mut client: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: `hwnd` is the popup window and `client` is a valid stack `RECT`.
    unsafe { GetClientRect(hwnd, &mut client) };
    let dpi = dpi_for(hwnd);
    let app = App::get();
    let st = status_of(&app.asio.get(), &app.status());
    hit(&layout(client, dpi), dpi, x, y, &st, loopback_live())
}

fn track_of(hwnd: HWND, output: bool) -> RECT {
    // SAFETY: `RECT` is a POD struct.
    let mut client: RECT = unsafe { std::mem::zeroed() };
    // SAFETY: `hwnd` is the popup window and `client` is a valid stack `RECT`.
    unsafe { GetClientRect(hwnd, &mut client) };
    layout(client, dpi_for(hwnd)).cols[col(output)].track
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // SAFETY: `hwnd` is the popup window passed by Win32 into `wndproc`.
    let repaint = || unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
    match msg {
        WM_CREATE => 0,
        // Everything is painted in WM_PAINT off a memory DC; letting the system
        // erase first is pure flicker.
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint(hwnd);
            0
        }
        WM_SETCURSOR => {
            let hand = matches!(
                HOVER.load(Ordering::Acquire),
                h if h == Hit::Gear as i32 || h == Hit::Status as i32 || h == Hit::Setup as i32
            );
            SetCursor(LoadCursorW(
                std::ptr::null_mut(),
                if hand { IDC_HAND } else { IDC_ARROW },
            ));
            1
        }
        WM_LBUTTONDOWN => {
            let (x, y) = lparam_point(lparam);
            if KEYBOARD.swap(false, Ordering::AcqRel) {
                repaint();
            }
            match current_hit(hwnd, x, y) {
                Some(Hit::Gear) | Some(Hit::Status) | Some(Hit::Setup) => open_settings(),
                Some(h @ (Hit::Track0 | Hit::Track1)) => {
                    let output = h == Hit::Track0;
                    DRAG.store(output as i32, Ordering::Release);
                    FOCUS.store(output as i32, Ordering::Release);
                    SetCapture(hwnd);
                    set_track(output, snap(percent_at(track_of(hwnd, output), y)));
                }
                None => {}
            }
            0
        }
        WM_MOUSEMOVE => {
            let (x, y) = lparam_point(lparam);
            let drag = DRAG.load(Ordering::Acquire);
            if drag >= 0 {
                let output = drag == 1;
                set_track(output, snap(percent_at(track_of(hwnd, output), y)));
                return 0;
            }
            let now = current_hit(hwnd, x, y).map_or(0, |h| h as i32);
            if HOVER.swap(now, Ordering::AcqRel) != now {
                repaint();
            }
            // Ask for WM_MOUSELEAVE so hover clears when the pointer exits.
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            TrackMouseEvent(&mut tme);
            0
        }
        WM_MOUSELEAVE => {
            if HOVER.swap(0, Ordering::AcqRel) != 0 {
                repaint();
            }
            0
        }
        WM_LBUTTONUP => {
            if DRAG.swap(-1, Ordering::AcqRel) >= 0 {
                ReleaseCapture();
                repaint();
            }
            0
        }
        WM_CAPTURECHANGED => {
            if DRAG.swap(-1, Ordering::AcqRel) >= 0 {
                repaint();
            }
            0
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_point(lparam);
            match current_hit(hwnd, x, y) {
                Some(Hit::Track0) => set_track(true, 100), // back to unity
                Some(Hit::Track1) => set_track(false, 100),
                _ => {}
            }
            0
        }
        WM_MOUSEWHEEL => {
            static WHEEL_ACCUM: std::sync::Mutex<(i32, i32)> = std::sync::Mutex::new((-1, 0));
            // Wheel coordinates are screen-relative, unlike every other mouse
            // message here.
            let (sx, sy) = lparam_point(lparam);
            let mut pt = windows_sys::Win32::Foundation::POINT { x: sx, y: sy };
            windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
            let delta = ((wparam >> 16) & 0xFFFF) as u16 as i16 as i32;
            let output = match current_hit(hwnd, pt.x, pt.y) {
                Some(Hit::Track0) => true,
                Some(Hit::Track1) => false,
                _ => FOCUS.load(Ordering::Acquire) == 1,
            };
            let steps = {
                let mut w = WHEEL_ACCUM
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let target = i32::from(output);
                if w.0 != target {
                    *w = (target, 0);
                }
                accumulate_wheel_delta(&mut w.1, delta)
            };
            if steps != 0 {
                nudge(output, steps * WHEEL_STEP);
            }
            0
        }
        WM_KEYDOWN => {
            let output = FOCUS.load(Ordering::Acquire) == 1;
            KEYBOARD.store(true, Ordering::Release);
            match wparam as u16 {
                k if k == VK_ESCAPE => hide(),
                k if k == VK_UP => nudge(output, KEY_STEP),
                k if k == VK_DOWN => nudge(output, -KEY_STEP),
                k if k == VK_PRIOR => nudge(output, PAGE_STEP),
                k if k == VK_NEXT => nudge(output, -PAGE_STEP),
                k if k == VK_HOME => {
                    set_track(output, marquee_asio_shared::volume::MAX_PERCENT as i32)
                }
                k if k == VK_END => set_track(output, 0),
                k if k == VK_TAB || k == VK_LEFT || k == VK_RIGHT => {
                    FOCUS.store(if output { 0 } else { 1 }, Ordering::Release);
                }
                _ => {}
            }
            repaint();
            0
        }
        // Clicking anywhere else is how the user dismisses this.
        WM_ACTIVATE if (wparam & 0xFFFF) as u32 == WA_INACTIVE => {
            hide();
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACK: RECT = RECT {
        left: 10,
        top: 20,
        right: 14,
        bottom: 220,
    };

    fn client() -> RECT {
        let (w, h) = window_size(96);
        RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }
    }

    #[test]
    fn percent_is_inverted_and_clamped() {
        // Top of the travel is the maximum, bottom is silence.
        assert_eq!(percent_at(TRACK, TRACK.top), 200);
        assert_eq!(percent_at(TRACK, TRACK.bottom), 0);
        assert_eq!(percent_at(TRACK, (TRACK.top + TRACK.bottom) / 2), 100);
        // Dragging past either end saturates rather than wrapping.
        assert_eq!(percent_at(TRACK, TRACK.top - 500), 200);
        assert_eq!(percent_at(TRACK, TRACK.bottom + 500), 0);
    }

    #[test]
    fn percent_and_y_round_trip() {
        for p in [0u32, 25, 50, 100, 137, 200] {
            assert_eq!(percent_at(TRACK, y_for_percent(TRACK, p)) as u32, p);
        }
    }

    #[test]
    fn unity_sits_at_the_midpoint_of_a_0_200_scale() {
        // If this ever drifts, the tick lies about where "unchanged" is.
        assert_eq!(y_for_percent(TRACK, 100), (TRACK.top + TRACK.bottom) / 2);
    }

    #[test]
    fn drags_near_unity_snap_to_it() {
        assert_eq!(snap(97), 100);
        assert_eq!(snap(103), 100);
        assert_eq!(snap(96), 96);
        assert_eq!(snap(150), 150);
    }

    #[test]
    fn columns_are_centred_and_everything_fits() {
        for dpi in [96, 144, 192] {
            let (w, h) = window_size(dpi);
            let c = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            let l = layout(c, dpi);
            let (a, b) = (&l.cols[0].area, &l.cols[1].area);
            assert!(
                (a.left - c.left - (c.right - b.right)).abs() <= 1,
                "uneven margins at {dpi}"
            );
            for col in &l.cols {
                assert!(col.caption.bottom <= c.bottom, "caption clipped at {dpi}");
                assert!(col.track.top > col.label.bottom - 1);
            }
            assert!(l.gear.right <= c.right && l.status.bottom <= l.card.top);
            // Both columns sit inside the mixer card, which sits inside the
            // popup with its padding intact.
            for col in &l.cols {
                assert!(col.area.left >= l.card.left && col.area.right <= l.card.right);
                assert!(col.area.top >= l.card.top && col.area.bottom <= l.card.bottom);
            }
            assert!(
                l.card.bottom <= c.bottom - dpi_scale(metric::PAD, dpi) + 2,
                "card clipped at {dpi}"
            );
            assert!(l.icon.right <= l.title.left && l.title.right <= l.gear.left);
        }
    }

    #[test]
    fn status_text_names_no_particular_app() {
        let a = marquee_asio_shared::AsioSettings::default();
        for reg in [
            RegStatus::Unavailable,
            RegStatus::NotRegistered,
            RegStatus::Stale("x".into()),
            RegStatus::UpdatePending,
            RegStatus::Registered,
        ] {
            let t = status_of(&a, &reg).text.to_lowercase();
            assert!(!t.contains("game") && !t.contains("obs"), "{t}");
        }
        assert_eq!(
            status_of(&a, &RegStatus::UpdatePending).text,
            "Update installs when idle"
        );
    }

    #[test]
    fn hits_find_the_right_target() {
        let c = client();
        let l = layout(c, 96);
        let st = Status {
            text: String::new(),
            ok: false,
            actionable: true,
        };
        let mid = |r: RECT| ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
        let (x, y) = mid(l.gear);
        assert_eq!(hit(&l, 96, x, y, &st, true), Some(Hit::Gear));
        let (x, y) = mid(l.status);
        assert_eq!(hit(&l, 96, x, y, &st, true), Some(Hit::Status));
        let (x, y) = mid(l.cols[1].track);
        assert_eq!(hit(&l, 96, x, y, &st, true), Some(Hit::Track1));
        // A pointer a little off the thin track still grabs it.
        assert_eq!(hit(&l, 96, x + 20, y, &st, true), Some(Hit::Track1));
        let (x, y) = mid(l.cols[1].caption);
        assert_eq!(hit(&l, 96, x, y, &st, false), Some(Hit::Setup));
    }

    #[test]
    fn status_reports_the_blocker_before_the_driver() {
        let mut a = marquee_asio_shared::AsioSettings::default();
        let s = status_of(&a, &RegStatus::NotRegistered);
        assert!(!s.ok && s.actionable && s.text.contains("not installed"));
        let s = status_of(&a, &RegStatus::Registered);
        assert!(!s.ok && s.actionable && s.text.contains("audio interface"));
        a.output_asio_driver = "Focusrite USB ASIO".into();
        let s = status_of(&a, &RegStatus::Registered);
        assert!(s.ok && !s.actionable && s.text == "Focusrite USB ASIO");
        // An unregistered driver is the bigger problem of the two.
        assert!(!status_of(&a, &RegStatus::NotRegistered).ok);
        // Nothing for the user to do while an update waits for the driver to be free.
        assert!(!status_of(&a, &RegStatus::UpdatePending).actionable);
        // Nor when a newer build's driver is installed: it works as it is.
        let newer = RegStatus::NewerInstalled {
            app: "Example App".into(),
            version: "2026.11.15.1".into(),
        };
        let s = status_of(&a, &newer);
        assert!(s.ok && !s.actionable && s.text == "Focusrite USB ASIO");
    }

    #[test]
    fn clamping_keeps_the_popup_on_screen() {
        let area = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        // Bottom taskbar: anchored above the icon, fits as asked.
        assert_eq!(clamp_to(area, 1700, 800, 150, 240), (1700, 800));
        // Top taskbar puts the anchor near y=0, so the popup would sit
        // off-screen above it.
        assert_eq!(clamp_to(area, 1700, -200, 150, 240), (1700, 0));
        // Right-hand taskbar pushes it past the right edge.
        assert_eq!(clamp_to(area, 1900, 500, 150, 240), (1770, 500));
    }

    #[test]
    fn wheel_accumulator_collects_fractional_touchpad_deltas() {
        let mut acc = 0;
        assert_eq!(accumulate_wheel_delta(&mut acc, 40), 0);
        assert_eq!(accumulate_wheel_delta(&mut acc, 40), 0);
        assert_eq!(accumulate_wheel_delta(&mut acc, 50), 1);
        assert_eq!(acc, 10);
        assert_eq!(accumulate_wheel_delta(&mut acc, -130), -1);
        assert_eq!(acc, 0);
    }
}
