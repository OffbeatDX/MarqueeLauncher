//! Look and feel shared by the fader popup and the settings window: the Marquee
//! family palette (obsidian-plum surfaces in dark mode, calm warm neutrals in
//! light, and Marquee ASIO's own sky-teal accent), the window chrome (title bar
//! tinted to the window, rounded corners, dark menus), the type ramp, and the
//! small drawing kit both windows paint with.
//!
//! # Why the shapes are rasterised by hand
//!
//! GDI's `RoundRect` and `Ellipse` don't anti-alias, so pill buttons, 12 px card
//! corners and fader thumbs come out stair-stepped. Every window here paints
//! into a 32-bit DIB section first (see [`double_buffered`] and
//! [`buffered_into`]), and the shape helpers write coverage-blended pixels into
//! it straight from a signed-distance function. Text still goes through GDI,
//! ClearType and all, into the same bitmap. A DC without a DIB behind it falls
//! back to plain GDI shapes, so nothing breaks, it's just less smooth.
//!
//! Windows exposes the light/dark preference as a registry value rather than a
//! system colour. It's cheap to read, so the palette is rebuilt on every paint;
//! `WM_SETTINGCHANGE` only has to trigger a repaint.

use windows_sys::Win32::Foundation::{COLORREF, HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse, FillRect,
    RoundRect, SelectObject, SetBkMode, SetTextColor, CLEARTYPE_QUALITY, DEFAULT_CHARSET,
    DRAW_TEXT_FORMAT, FF_DONTCARE, HDC, HFONT, HGDIOBJ, PS_SOLID, TRANSPARENT,
};

use crate::win::{dpi_scale, wide};

/// `COLORREF` is `0x00BBGGRR`, not RGB.
pub const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

/// Linear blend of two colours, `t` in 0..=255 towards `b`.
pub fn mix(a: COLORREF, b: COLORREF, t: u32) -> COLORREF {
    let ch = |c: COLORREF, s: u32| (c >> s) & 0xFF;
    let m = |s| (ch(a, s) * (255 - t) + ch(b, s) * t) / 255;
    m(0) | (m(8) << 8) | (m(16) << 16)
}

#[derive(Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    /// Window background, and the title bar on Windows 11.
    pub bg: COLORREF,
    /// Cards and grouped surfaces on top of `bg`.
    pub card: COLORREF,
    pub card_border: COLORREF,
    /// Hairlines between rows inside a card.
    pub divider: COLORREF,
    /// Hover wash for icon buttons and clickable rows.
    pub hover: COLORREF,
    /// Held-down wash.
    pub press: COLORREF,
    /// Secondary button face, and its hover shade.
    pub button: COLORREF,
    pub button_hover: COLORREF,
    pub text: COLORREF,
    pub dim: COLORREF,
    /// The quietest text: hints, version numbers.
    pub faint: COLORREF,
    /// Marquee ASIO's sky-teal, in the shade that reads on this theme.
    pub accent: COLORREF,
    /// Text drawn on an accent fill.
    pub on_accent: COLORREF,
    /// Unfilled slider track.
    pub track: COLORREF,
    /// Fader thumb face.
    pub thumb: COLORREF,
    /// Above-unity volume: louder than the source, and it can clip.
    pub boost: COLORREF,
    pub ok: COLORREF,
    pub caution: COLORREF,
    pub critical: COLORREF,
}

impl Palette {
    /// The fill of a status note that wants the user's attention: the accent,
    /// washed into the window background (12% accent tint).
    pub fn attention_fill(&self) -> COLORREF {
        mix(self.bg, self.accent, if self.dark { 31 } else { 22 })
    }

    /// Its border (`accent @ 55%`).
    pub fn attention_border(&self) -> COLORREF {
        mix(self.bg, self.accent, if self.dark { 120 } else { 110 })
    }
}

// Obsidian-plum surfaces for dark mode.
const DARK: Palette = Palette {
    dark: true,
    bg: rgb(12, 11, 16),          // #0c0b10
    card: rgb(23, 21, 30),        // #17151e
    card_border: rgb(42, 39, 54), // #2a2736: #ffffff14 over the card
    divider: rgb(37, 34, 48),     // #252230
    hover: rgb(34, 31, 43),       // #221f2b
    press: rgb(46, 42, 58),
    button: rgb(34, 31, 43),
    button_hover: rgb(45, 41, 57),
    text: rgb(243, 240, 247),  // #f3f0f7
    dim: rgb(169, 163, 182),   // #a9a3b6
    faint: rgb(146, 141, 160), // #928da0
    accent: rgb(92, 200, 255), // #5cc8ff
    on_accent: rgb(10, 22, 32),
    track: rgb(52, 48, 66),
    thumb: rgb(48, 44, 60),
    boost: rgb(255, 138, 128), // #ff8a80
    ok: rgb(110, 214, 160),
    caution: rgb(255, 200, 112),
    critical: rgb(255, 138, 128),
};

// The family's light palette: calm, slightly warm neutrals.
const LIGHT: Palette = Palette {
    dark: false,
    bg: rgb(246, 245, 250),          // #f6f5fa
    card: rgb(255, 255, 255),        // #ffffff
    card_border: rgb(228, 225, 237), // #e4e1ed
    divider: rgb(235, 232, 242),     // #ebe8f2
    hover: rgb(238, 236, 245),       // #eeecf5
    press: rgb(228, 225, 237),
    button: rgb(244, 242, 249), // #f4f2f9
    button_hover: rgb(235, 232, 243),
    text: rgb(24, 21, 32),     // #181520
    dim: rgb(92, 86, 109),     // #5c566d
    faint: rgb(122, 115, 140), // #7a738c
    accent: rgb(14, 124, 168), // #0e7ca8
    on_accent: rgb(255, 255, 255),
    track: rgb(217, 213, 227),
    thumb: rgb(255, 255, 255),
    boost: rgb(204, 70, 60),
    ok: rgb(20, 128, 74),
    caution: rgb(166, 98, 0),
    critical: rgb(196, 43, 28),
};

pub fn palette() -> Palette {
    if is_dark() {
        DARK
    } else {
        LIGHT
    }
}

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

/// `AppsUseLightTheme`. Missing means light, which is what Windows assumes.
pub fn is_dark() -> bool {
    read_dword(PERSONALIZE, "AppsUseLightTheme").is_some_and(|v| v == 0)
}

fn read_dword(subkey: &str, name: &str) -> Option<u32> {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut value: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `subkey` and `name` are NUL-terminated UTF-16 buffers, and `value`
    // is a stack `u32` whose size in bytes is `size`.
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(subkey).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut value as *mut u32).cast(),
            &mut size,
        )
    };
    (rc == 0).then_some(value)
}

// ---- window chrome ----

/// Dark title bar, a caption tinted to the window background (Windows 11), a
/// subtle border, and, when `round`, DWM's rounded corners. Returns whether DWM
/// took the corner request (Windows 11); on Windows 10 the caller draws its own
/// border instead.
pub fn apply_chrome(hwnd: HWND, p: &Palette, round: bool) -> bool {
    use windows_sys::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR,
        DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    // SAFETY: `hwnd` is a valid window handle and `&value` is a 4-byte `u32`.
    let set = |attr: i32, value: u32| unsafe {
        DwmSetWindowAttribute(hwnd, attr as u32, (&value as *const u32).cast(), 4) == 0
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, p.dark as u32);
    allow_dark_for_window(hwnd, p.dark);
    // Windows 10 rejects these two and keeps its own caption, which is fine:
    // the dark-mode flag above already matches it to the theme.
    set(DWMWA_CAPTION_COLOR, p.bg);
    set(DWMWA_TEXT_COLOR, p.text);
    set(DWMWA_BORDER_COLOR, p.card_border);
    round && set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND as u32)
}

/// Theme a native child control for the current mode. Common Controls v6 has
/// dark variants of its visual styles; they're selected by class name.
pub fn theme_control(hwnd: HWND, class: &str, dark: bool) {
    use windows_sys::Win32::UI::Controls::SetWindowTheme;
    allow_dark_for_window(hwnd, dark);
    let name = match (class, dark) {
        ("COMBOBOX", true) => "DarkMode_CFD",
        (_, true) => "DarkMode_Explorer",
        _ => "Explorer",
    };
    // SAFETY: `hwnd` is valid and `name` is NUL-terminated via `wide`.
    unsafe { SetWindowTheme(hwnd, wide(name).as_ptr(), std::ptr::null()) };
}

/// uxtheme's dark-mode entry points are exported by ordinal only. They have been
/// stable since Windows 10 1903 and are what Explorer, Notepad and Terminal use
/// for their own menus; if they are ever missing, menus just stay light.
fn uxtheme_ordinal(ordinal: usize) -> Option<unsafe extern "system" fn() -> isize> {
    use std::sync::OnceLock;
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    static UXTHEME: OnceLock<usize> = OnceLock::new();
    let lib = *UXTHEME.get_or_init(|| {
        // SAFETY: `"uxtheme.dll"` is a NUL-terminated UTF-16 string; the handle
        // is cached for the lifetime of the process so the module refcount is
        // incremented at most once.
        unsafe { LoadLibraryW(wide("uxtheme.dll").as_ptr()) as usize }
    }) as windows_sys::Win32::Foundation::HMODULE;
    if lib.is_null() {
        return None;
    }
    // SAFETY: `lib` is a loaded module handle and `ordinal` is cast as an
    // integer ordinal for `GetProcAddress`.
    unsafe { GetProcAddress(lib, ordinal as *const u8) }
}

/// Let menus and control scrollbars follow the system theme (call once at
/// startup, and again when the theme changes).
pub fn follow_system_theme_for_menus() {
    // #135 SetPreferredAppMode(AllowDark = 1), #136 FlushMenuThemes().
    // SAFETY: Ordinals #135 and #136 in `uxtheme.dll` have signatures
    // `extern "system" fn(i32) -> i32` and `extern "system" fn()`.
    unsafe {
        if let Some(f) = uxtheme_ordinal(135) {
            let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            set_mode(1);
        }
        if let Some(f) = uxtheme_ordinal(136) {
            let flush: unsafe extern "system" fn() = std::mem::transmute(f);
            flush();
        }
    }
}

fn allow_dark_for_window(hwnd: HWND, dark: bool) {
    // #133 AllowDarkModeForWindow(HWND, BOOL).
    // SAFETY: Ordinal #133 in `uxtheme.dll` has signature `extern "system" fn(HWND, i32) -> i32`.
    unsafe {
        if let Some(f) = uxtheme_ordinal(133) {
            let allow: unsafe extern "system" fn(HWND, i32) -> i32 = std::mem::transmute(f);
            allow(hwnd, dark as i32);
        }
    }
}

// ---- fonts ----

/// The type ramp, at one DPI (px at 96 DPI): 13 small, 14 body, 16 title, 22 heading.
pub struct Fonts {
    /// The window's own name, in the display cut.
    pub title: HFONT,
    /// Card headings.
    pub heading: HFONT,
    pub body: HFONT,
    pub strong: HFONT,
    pub caption: HFONT,
    pub value: HFONT,
    pub mono: HFONT,
    /// Segoe Fluent Icons (Windows 11) or Segoe MDL2 Assets (Windows 10).
    pub icons: HFONT,
    pub icons_small: HFONT,
}

/// The faces to use: Segoe UI Variable where Windows ships it (11), as Marquee
/// Player does, else Segoe UI.
struct Faces {
    text: &'static str,
    display: &'static str,
    icons: &'static str,
}

fn faces() -> Faces {
    let has = |file: &str| std::path::Path::new(&windows_font(file)).exists();
    let (text, display) = if has("SegUIVar.ttf") {
        ("Segoe UI Variable Text", "Segoe UI Variable Display")
    } else {
        ("Segoe UI", "Segoe UI")
    };
    let icons = if has("SegoeIcons.ttf") {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    };
    Faces {
        text,
        display,
        icons,
    }
}

impl Fonts {
    pub fn new(dpi: u32) -> Fonts {
        let f = faces();
        Fonts {
            title: font(dpi, 22, 600, f.display),
            heading: font(dpi, 16, 600, f.display),
            body: font(dpi, 14, 400, f.text),
            strong: font(dpi, 14, 600, f.text),
            caption: font(dpi, 13, 400, f.text),
            value: font(dpi, 16, 600, f.text),
            mono: font(dpi, 13, 400, "Cascadia Mono"),
            icons: font(dpi, 16, 400, f.icons),
            icons_small: font(dpi, 12, 400, f.icons),
        }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        for f in [
            self.title,
            self.heading,
            self.body,
            self.strong,
            self.caption,
            self.value,
            self.mono,
            self.icons,
            self.icons_small,
        ] {
            // SAFETY: Each `HFONT` handle is owned by `self` and deleted once on drop.
            unsafe { DeleteObject(f as HGDIOBJ) };
        }
    }
}

fn windows_font(file: &str) -> String {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    format!("{root}\\Fonts\\{file}")
}

fn font(dpi: u32, px: i32, weight: i32, face: &str) -> HFONT {
    // SAFETY: `face` is NUL-terminated via `wide`.
    unsafe {
        CreateFontW(
            -dpi_scale(px, dpi),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            CLEARTYPE_QUALITY as u32,
            FF_DONTCARE as u32,
            wide(face).as_ptr(),
        )
    }
}

/// Icon glyphs (same code points in both icon fonts).
pub mod glyph {
    pub const SETTINGS: &str = "\u{E713}";
    pub const COPY: &str = "\u{E8C8}";
    pub const OPEN: &str = "\u{E8A7}";
    pub const CHEVRON: &str = "\u{E76C}";
    pub const CHECK: &str = "\u{E73E}";
    pub const INFO: &str = "\u{E946}";
    pub const SYNC: &str = "\u{E895}";
    pub const WARNING: &str = "\u{E7BA}";
}

// ---- drawing ----

pub fn fill(dc: HDC, r: RECT, color: COLORREF) {
    // SAFETY: `dc` is a valid device context; `brush` is created and deleted locally.
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &r, brush);
        DeleteObject(brush as HGDIOBJ);
    }
}

/// Rounded rectangle with an optional 1px outline (`None` = no outline).
/// `radius` is the corner radius; half the height makes a pill.
pub fn rounded(dc: HDC, r: RECT, radius: i32, color: COLORREF, outline: Option<COLORREF>) {
    let stroke = outline.map(|c| (c, 1.0));
    if shape(dc, r, radius as f32, |_| Some(color), stroke) {
        return;
    }
    // SAFETY: `dc` is a valid device context; GDI objects are restored and deleted locally.
    unsafe {
        let brush = CreateSolidBrush(color);
        let pen = CreatePen(PS_SOLID, 1, outline.unwrap_or(color));
        let ob = SelectObject(dc, brush as HGDIOBJ);
        let op = SelectObject(dc, pen as HGDIOBJ);
        // RoundRect's corner argument is the ellipse *diameter*.
        RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        DeleteObject(brush as HGDIOBJ);
        DeleteObject(pen as HGDIOBJ);
    }
}

/// A fully rounded (pill) shape: buttons, chips, the fader popup's status row.
pub fn pill(dc: HDC, r: RECT, color: COLORREF, outline: Option<COLORREF>) {
    rounded(dc, r, (r.bottom - r.top) / 2, color, outline);
}

/// A rounded shape whose fill runs from `top` to `bottom` down its height (the
/// fader's boost zone, warming towards the top).
pub fn rounded_gradient(dc: HDC, r: RECT, radius: i32, top: COLORREF, bottom: COLORREF) {
    let (t, h) = (r.top as f32, (r.bottom - r.top).max(1) as f32);
    let at = |y: f32| {
        Some(mix(
            top,
            bottom,
            (((y - t) / h).clamp(0.0, 1.0) * 255.0) as u32,
        ))
    };
    if !shape(dc, r, radius as f32, at, None) {
        rounded(dc, r, radius, mix(top, bottom, 128), None);
    }
}

/// A rounded outline with nothing filled inside (focus rings).
pub fn outline(dc: HDC, r: RECT, radius: i32, color: COLORREF, width: i32) {
    if shape(
        dc,
        r,
        radius as f32,
        |_| None,
        Some((color, width.max(1) as f32)),
    ) {
        return;
    }
    use windows_sys::Win32::Graphics::Gdi::{GetStockObject, NULL_BRUSH};
    // SAFETY: `dc` is a valid DC; `pen` is deselected and deleted before return.
    unsafe {
        let pen = CreatePen(PS_SOLID, width.max(1), color);
        let ob = SelectObject(dc, GetStockObject(NULL_BRUSH));
        let op = SelectObject(dc, pen as HGDIOBJ);
        RoundRect(dc, r.left, r.top, r.right, r.bottom, radius * 2, radius * 2);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        DeleteObject(pen as HGDIOBJ);
    }
}

pub fn circle(dc: HDC, cx: i32, cy: i32, radius: i32, color: COLORREF, outline: Option<COLORREF>) {
    let r = RECT {
        left: cx - radius,
        top: cy - radius,
        right: cx + radius + 1,
        bottom: cy + radius + 1,
    };
    let stroke = outline.map(|c| (c, 1.0));
    if shape(dc, r, radius as f32 + 0.5, |_| Some(color), stroke) {
        return;
    }
    // SAFETY: `dc` is a valid DC; `brush` and `pen` are restored and deleted before return.
    unsafe {
        let brush = CreateSolidBrush(color);
        let pen = CreatePen(PS_SOLID, 1, outline.unwrap_or(color));
        let ob = SelectObject(dc, brush as HGDIOBJ);
        let op = SelectObject(dc, pen as HGDIOBJ);
        Ellipse(dc, r.left, r.top, r.right, r.bottom);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        DeleteObject(brush as HGDIOBJ);
        DeleteObject(pen as HGDIOBJ);
    }
}

pub fn text(dc: HDC, s: &str, mut r: RECT, color: COLORREF, font: HFONT, flags: DRAW_TEXT_FORMAT) {
    // SAFETY: `dc` and `font` are valid GDI handles; `buf` is NUL-terminated.
    unsafe {
        let old = SelectObject(dc, font as HGDIOBJ);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, color);
        let mut buf = wide(s);
        DrawTextW(dc, buf.as_mut_ptr(), -1, &mut r, flags);
        SelectObject(dc, old);
    }
}

/// Width and height `s` needs in `font`, single line.
pub fn measure(dc: HDC, s: &str, font: HFONT) -> (i32, i32) {
    use windows_sys::Win32::Graphics::Gdi::{DT_CALCRECT, DT_SINGLELINE};
    // SAFETY: `dc` and `font` are valid GDI handles; `buf` is NUL-terminated.
    unsafe {
        let old = SelectObject(dc, font as HGDIOBJ);
        let mut r: RECT = std::mem::zeroed();
        let mut buf = wide(s);
        DrawTextW(
            dc,
            buf.as_mut_ptr(),
            -1,
            &mut r,
            DT_CALCRECT | DT_SINGLELINE,
        );
        SelectObject(dc, old);
        (r.right - r.left, r.bottom - r.top)
    }
}

/// Height `s` takes in `font` word-wrapped to `width`, so a block of text can be
/// centred whether it runs to one line or two.
pub fn measure_wrapped(dc: HDC, s: &str, font: HFONT, width: i32) -> i32 {
    use windows_sys::Win32::Graphics::Gdi::{DT_CALCRECT, DT_WORDBREAK};
    // SAFETY: `dc` and `font` are valid GDI handles; `buf` is NUL-terminated.
    unsafe {
        let old = SelectObject(dc, font as HGDIOBJ);
        let mut r = RECT {
            left: 0,
            top: 0,
            right: width.max(1),
            bottom: 0,
        };
        let mut buf = wide(s);
        DrawTextW(dc, buf.as_mut_ptr(), -1, &mut r, DT_CALCRECT | DT_WORDBREAK);
        SelectObject(dc, old);
        r.bottom - r.top
    }
}

/// The app's own icon (resource 1, the tile), drawn `size` px square at
/// `(x, y)`. Alpha-blended, so it sits cleanly on any surface. Nothing is drawn
/// in a dev build without embedded resources.
pub fn app_icon(dc: HDC, x: i32, y: i32, size: i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyIcon, DrawIconEx, LoadImageW, DI_NORMAL, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
    };
    // SAFETY: Loads resource #1 from the current executable if present, draws it
    // into valid `dc`, and destroys the loaded icon handle.
    unsafe {
        let hinstance =
            windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(std::ptr::null());
        // MAKEINTRESOURCE(1), at the exact size so Windows picks (or scales
        // from) the nearest image drawn for it.
        let icon = LoadImageW(
            hinstance,
            std::ptr::without_provenance::<u16>(1),
            IMAGE_ICON,
            size,
            size,
            LR_DEFAULTCOLOR,
        ) as HICON;
        if icon.is_null() {
            return;
        }
        DrawIconEx(
            dc,
            x,
            y,
            icon,
            size,
            size,
            0,
            std::ptr::null_mut(),
            DI_NORMAL,
        );
        DestroyIcon(icon);
    }
}

// ---- anti-aliased shapes ----

/// The 32-bit pixels behind a DC: only a DIB section this module made (see
/// [`with_dib`]), so the row order is known rather than guessed.
///
/// It can't be read back from the bitmap. `GetObjectW` reports a DIB
/// section's `dsBmih.biHeight` as positive even when it was created top-down
/// (negative height), so trusting it flipped every anti-aliased shape upside
/// down relative to the GDI text drawn into the same bitmap.
#[derive(Clone, Copy)]
struct Pixels {
    bmp: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

thread_local! {
    /// The DIBs [`with_dib`] currently has selected, innermost last. Painting
    /// is single-threaded per window, so a thread-local is enough.
    static CANVASES: std::cell::RefCell<Vec<Pixels>> = const { std::cell::RefCell::new(Vec::new()) };
}

impl Pixels {
    fn of(dc: HDC) -> Option<Pixels> {
        use windows_sys::Win32::Graphics::Gdi::{GdiFlush, GetCurrentObject, OBJ_BITMAP};
        // SAFETY: Queries the bitmap currently selected in `dc` and flushes
        // pending GDI operations before accessing the DIB pixel buffer.
        unsafe {
            let bmp = GetCurrentObject(dc, OBJ_BITMAP as u32);
            if bmp.is_null() {
                return None;
            }
            let found = CANVASES.with(|c| {
                c.borrow()
                    .iter()
                    .rev()
                    .find(|p| std::ptr::eq(p.bmp, bmp))
                    .copied()
            });
            if found.is_some() {
                // Text and fills are batched: let them land before touching
                // pixels, or a later flush would paint them over our shapes.
                GdiFlush();
            }
            found
        }
    }

    /// Index of pixel `(x, y)`. Our DIBs are top-down with a stride of exactly
    /// `w` (32-bit rows are always DWORD-aligned), so row 0 is the top.
    fn index(&self, x: i32, y: i32) -> usize {
        debug_assert!((0..self.w).contains(&x) && (0..self.h).contains(&y));
        (y * self.w + x) as usize
    }

    /// Blend `c` over the pixel at `(x, y)`, which must be in bounds.
    fn blend(&self, x: i32, y: i32, c: COLORREF, alpha: f32) {
        // SAFETY: callers clip x to 0..w and y to 0..h, keeping index in bounds.
        unsafe {
            let p = self.bits.add(self.index(x, y));
            *p = blend_px(*p, c, alpha);
        }
    }
}

/// A DIB pixel is `0x00RRGGBB`; a `COLORREF` is `0x00BBGGRR`.
fn blend_px(dst: u32, c: COLORREF, alpha: f32) -> u32 {
    let a = (alpha.clamp(0.0, 1.0) * 255.0 + 0.5) as u32;
    let src = [c & 0xFF, (c >> 8) & 0xFF, (c >> 16) & 0xFF]; // r g b
    let dst_rgb = [(dst >> 16) & 0xFF, (dst >> 8) & 0xFF, dst & 0xFF];
    let m = |i: usize| (src[i] * a + dst_rgb[i] * (255 - a) + 127) / 255;
    (m(0) << 16) | (m(1) << 8) | m(2)
}

/// Signed distance from `(px, py)` to a rounded rectangle centred on
/// `(cx, cy)` with half-extents `(hw, hh)` and corner radius `r` (negative
/// inside).
fn round_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    outside + qx.max(qy).min(0.0) - r
}

/// Rasterise a rounded rectangle into the DC's DIB: filled with `fill_at(y)`
/// (`None`: unfilled) and stroked inside its edge with `stroke`. Returns false,
/// having drawn nothing, when the DC has no DIB to draw into.
fn shape(
    dc: HDC,
    r: RECT,
    radius: f32,
    fill_at: impl Fn(f32) -> Option<COLORREF>,
    stroke: Option<(COLORREF, f32)>,
) -> bool {
    let Some(px) = Pixels::of(dc) else {
        return false;
    };
    if r.right <= r.left || r.bottom <= r.top {
        return true;
    }
    let hw = (r.right - r.left) as f32 / 2.0;
    let hh = (r.bottom - r.top) as f32 / 2.0;
    let rad = radius.clamp(0.0, hw.min(hh));
    let (cx, cy) = (r.left as f32 + hw, r.top as f32 + hh);
    let bw = stroke.map_or(0.0, |(_, w)| w);
    for y in r.top.max(0)..r.bottom.min(px.h) {
        let fy = y as f32 + 0.5;
        let fill = fill_at(fy);
        for x in r.left.max(0)..r.right.min(px.w) {
            let fx = x as f32 + 0.5;
            let d = round_rect_sdf(fx, fy, cx, cy, hw, hh, rad);
            let outer = (0.5 - d).clamp(0.0, 1.0);
            if outer <= 0.0 {
                continue;
            }
            let inner = (0.5 - (d + bw)).clamp(0.0, 1.0);
            let (color, alpha) = match (fill, stroke) {
                (Some(f), None) => (f, outer),
                (Some(f), Some((s, _))) => (mix(s, f, (inner * 255.0) as u32), outer),
                (None, Some((s, _))) => (s, outer - inner),
                (None, None) => return true,
            };
            if alpha > 0.0 {
                px.blend(x, y, color, alpha);
            }
        }
    }
    true
}

// ---- buffering ----

/// A memory DC with a top-down 32-bit DIB of `w` x `h` selected, for the
/// lifetime of `draw`. Returns false if the bitmap couldn't be made.
fn with_dib(reference: HDC, w: i32, h: i32, draw: impl FnOnce(HDC)) -> bool {
    use windows_sys::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, DeleteDC, GdiFlush, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS,
    };
    // SAFETY: Creates a memory DC and top-down 32-bit DIB, registers `Pixels`
    // in `CANVASES` only for the duration of `draw`, flushes GDI, then unregisters
    // and frees the bitmap and DC before returning.
    unsafe {
        let mem = CreateCompatibleDC(reference);
        if mem.is_null() {
            return false;
        }
        let mut bi: BITMAPINFO = std::mem::zeroed();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w.max(1),
            biHeight: -h.max(1), // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..std::mem::zeroed()
        };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(mem, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
        if bmp.is_null() {
            DeleteDC(mem);
            return false;
        }
        let old = SelectObject(mem, bmp as HGDIOBJ);
        CANVASES.with(|c| {
            c.borrow_mut().push(Pixels {
                bmp: bmp as HGDIOBJ,
                bits: bits.cast(),
                w: w.max(1),
                h: h.max(1),
            })
        });
        draw(mem);
        GdiFlush();
        CANVASES.with(|c| c.borrow_mut().retain(|p| !std::ptr::eq(p.bmp, bmp)));
        SelectObject(mem, old);
        DeleteObject(bmp as HGDIOBJ);
        DeleteDC(mem);
        true
    }
}

/// Paint `r` of `target` through an off-screen DIB: `draw` gets a DC whose
/// origin is `r`'s top-left and the local rect. Used for owner-drawn controls.
pub fn buffered_into(target: HDC, r: RECT, draw: impl FnOnce(HDC, RECT)) {
    use windows_sys::Win32::Graphics::Gdi::{BitBlt, SRCCOPY};
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let local = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    let mut draw = Some(draw);
    let ok = with_dib(target, w, h, |mem| {
        if let Some(d) = draw.take() {
            d(mem, local);
        }
        // SAFETY: `target` and `mem` are live DCs with valid bounds.
        unsafe { BitBlt(target, r.left, r.top, w, h, mem, 0, 0, SRCCOPY) };
    });
    if !ok {
        // No bitmap: paint directly, offset so the callee's rect still works.
        if let Some(d) = draw.take() {
            use windows_sys::Win32::Graphics::Gdi::SetViewportOrgEx;
            // SAFETY: `target` is a valid DC; viewport origin is restored after `d`.
            unsafe {
                let mut prev = std::mem::zeroed();
                SetViewportOrgEx(target, r.left, r.top, &mut prev);
                d(target, local);
                SetViewportOrgEx(target, prev.x, prev.y, std::ptr::null_mut());
            }
        }
    }
}

/// Paint into an off-screen bitmap and blit once: the passes overlap, and
/// painting straight to the window flickers while dragging.
pub fn double_buffered(hwnd: HWND, draw: impl FnOnce(HDC, RECT)) {
    use windows_sys::Win32::Graphics::Gdi::{BeginPaint, EndPaint, PAINTSTRUCT};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetClientRect;
    // SAFETY: `hwnd` is a live window inside `WM_PAINT`; `BeginPaint`/`EndPaint` are paired.
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let dc = BeginPaint(hwnd, &mut ps);
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut client);
        buffered_into(dc, client, draw);
        EndPaint(hwnd, &ps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorref_is_bgr() {
        assert_eq!(rgb(0x11, 0x22, 0x33), 0x0033_2211);
    }

    #[test]
    fn mix_hits_both_ends() {
        let (a, b) = (rgb(0, 100, 200), rgb(200, 100, 0));
        assert_eq!(mix(a, b, 0), a);
        assert_eq!(mix(a, b, 255), b);
        assert_eq!(mix(a, b, 128), rgb(100, 100, 99));
    }

    /// WCAG relative luminance, for real contrast ratios.
    fn luminance(c: COLORREF) -> f32 {
        let lin = |v: u32| {
            let v = v as f32 / 255.0;
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c & 0xFF) + 0.7152 * lin((c >> 8) & 0xFF) + 0.0722 * lin((c >> 16) & 0xFF)
    }

    fn contrast(a: COLORREF, b: COLORREF) -> f32 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn both_palettes_keep_text_readable() {
        for p in [DARK, LIGHT] {
            assert!(contrast(p.text, p.card) >= 12.0);
            assert!(contrast(p.dim, p.card) >= 4.5);
            // The quietest text (version numbers) is meant to recede, not vanish.
            assert!(contrast(p.faint, p.bg) >= 3.5);
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            // The status note's attention fill still carries body text.
            assert!(contrast(p.text, p.attention_fill()) >= 12.0);
            // Boost values are read as numbers on the card.
            assert!(contrast(p.boost, p.card) >= 3.0);
        }
    }

    #[test]
    fn the_family_palette_is_the_marquee_one() {
        assert_eq!(DARK.bg, rgb(0x0c, 0x0b, 0x10));
        assert_eq!(DARK.card, rgb(0x17, 0x15, 0x1e));
        assert_eq!(DARK.accent, rgb(92, 200, 255));
        assert_eq!(LIGHT.bg, rgb(0xf6, 0xf5, 0xfa));
        assert_eq!(LIGHT.accent, rgb(14, 124, 168));
    }

    #[test]
    fn pixels_blend_in_dib_order() {
        // DIB pixels are 0x00RRGGBB; a full-strength red COLORREF lands as red.
        assert_eq!(blend_px(0, rgb(255, 0, 0), 1.0), 0x00FF_0000);
        assert_eq!(blend_px(0x0012_3456, rgb(255, 0, 0), 0.0), 0x0012_3456);
        assert_eq!(blend_px(0, rgb(0, 0, 255), 1.0), 0x0000_00FF);
    }

    /// A canvas is top-down: pixel `(x, y)` lives at `y * w + x`.
    #[test]
    fn canvas_rows_run_top_down() {
        let px = Pixels {
            bmp: std::ptr::null_mut(),
            bits: std::ptr::null_mut(),
            w: 40,
            h: 10,
        };
        assert_eq!(px.index(0, 0), 0);
        assert_eq!(px.index(3, 0), 3);
        assert_eq!(px.index(0, 1), 40);
        assert_eq!(px.index(7, 9), 9 * 40 + 7);
    }

    /// The real bug: hand-rasterised shapes and GDI must agree on which way is
    /// up in the same bitmap. Draw a shape in the top band and check, through
    /// GDI's own `GetPixel`, that it landed at the top; then let GDI fill the
    /// bottom band and check the raw pixels see it at the bottom.
    #[test]
    fn shapes_and_gdi_share_one_orientation() {
        use windows_sys::Win32::Graphics::Gdi::GetPixel;
        let (w, h) = (24, 20);
        let red = rgb(255, 0, 0);
        let blue = rgb(0, 0, 255);
        let ran = with_dib(std::ptr::null_mut(), w, h, |dc| {
            let px = Pixels::of(dc).expect("with_dib's bitmap is a known canvas");
            assert_eq!((px.w, px.h), (w, h));
            let top = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: 4,
            };
            assert!(shape(dc, top, 0.0, |_| Some(red), None));
            unsafe {
                assert_eq!(
                    GetPixel(dc, 10, 1),
                    red,
                    "shape drawn at the top reads back at the top"
                );
                assert_ne!(GetPixel(dc, 10, h - 2), red, "...and not at the bottom");
            }
            fill(
                dc,
                RECT {
                    left: 0,
                    top: h - 4,
                    right: w,
                    bottom: h,
                },
                blue,
            );
            let px = Pixels::of(dc).unwrap(); // flushes the fill
            let at = |x: i32, y: i32| unsafe { *px.bits.add(px.index(x, y)) };
            // DIB order is 0x00RRGGBB.
            assert_eq!(
                at(10, h - 2),
                0x0000_00FF,
                "GDI's bottom fill is in the bottom rows"
            );
            assert_eq!(at(10, 1), 0x00FF_0000, "the shape stays in the top rows");
        });
        assert!(ran, "couldn't make a DIB section");
        // Once the bitmap is gone it is no longer a canvas.
        CANVASES.with(|c| assert!(c.borrow().is_empty()));
    }

    #[test]
    fn a_dc_without_our_dib_falls_back_to_gdi() {
        use windows_sys::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC};
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            assert!(Pixels::of(dc).is_none());
            DeleteDC(dc);
        }
    }

    #[test]
    fn rounded_rect_distance_is_signed() {
        // Centre: deep inside. Edge midpoint: on it. A corner pixel of a
        // well-rounded rect: outside.
        assert!(round_rect_sdf(50.0, 20.0, 50.0, 20.0, 50.0, 20.0, 12.0) < -10.0);
        assert!(round_rect_sdf(0.0, 20.0, 50.0, 20.0, 50.0, 20.0, 12.0).abs() < 1e-4);
        assert!(round_rect_sdf(0.5, 0.5, 50.0, 20.0, 50.0, 20.0, 12.0) > 3.0);
    }
}
