//! Borderless fullscreen vs windowed mode.
//!
//! Keep `PREFERRED_*` / `MIN_*` in sync with `app.slint` preferred-* and min-*.

use crate::monitor::MonInfo;
use crate::AppWindow;
use marquee_core::window_math::{compute_windowed_size, fit_scale, minimum_size};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};

#[cfg(target_os = "linux")]
pub(crate) mod linux;

pub(crate) fn is_wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Sync `viewport-w` / `viewport-h` on the Slint root from the native window (logical px).
pub fn sync_viewport(app: &AppWindow) {
    let sz = app.window().size();
    if sz.width == 0 || sz.height == 0 {
        return;
    }
    let scale = app.window().scale_factor().max(0.1);
    let w = (sz.width as f32 / scale).round() as i32;
    let h = (sz.height as f32 / scale).round() as i32;
    if app.get_viewport_w() != w {
        app.set_viewport_w(w);
    }
    if app.get_viewport_h() != h {
        app.set_viewport_h(h);
    }
}

pub fn defer_viewport_sync(app: &AppWindow) {
    sync_viewport(app);
    let aw = app.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = aw.upgrade() else { return };
        sync_viewport(&app);
    });
}

pub fn apply(app: &AppWindow, fullscreen: bool) {
    if fullscreen {
        let target = target_monitor(app);
        if let Some(mon) = target.as_ref().filter(|_| !is_wayland()) {
            app.window()
                .set_position(PhysicalPosition::new(mon.left, mon.top));
        }
        app.window().set_fullscreen(true);
        #[cfg(target_os = "linux")]
        linux::request_primary(app, target);
        defer_viewport_sync(app);
        return;
    }

    #[cfg(target_os = "linux")]
    linux::cancel_primary();
    app.window().set_fullscreen(false);
    let aw = app.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = aw.upgrade() else { return };
        if let Some(mon) = target_monitor(&app) {
            place_windowed(&app, mon);
        }
        defer_viewport_sync(&app);
    });
}

/// The monitor the window goes on: the primary one on Windows.
#[cfg(windows)]
fn target_monitor(_app: &AppWindow) -> Option<MonInfo> {
    let snap = crate::monitor::snapshot();
    snap.monitors
        .iter()
        .find(|m| m.primary)
        .cloned()
        .or_else(|| snap.monitors.first().cloned())
}

/// Linux desktop tools know the primary output even before winit maps the
/// window. Fall back to winit when the desktop has no monitor information.
#[cfg(not(windows))]
fn target_monitor(app: &AppWindow) -> Option<MonInfo> {
    #[cfg(target_os = "linux")]
    if let Some(mon) = linux::primary(&crate::monitor::snapshot().monitors) {
        return Some(mon.clone());
    }
    app.window()
        .with_winit_window(|w| {
            #[cfg(target_os = "linux")]
            let m = linux::fallback_monitor(w)?;
            #[cfg(not(target_os = "linux"))]
            let m = w.current_monitor().or_else(|| w.primary_monitor())?;
            let pos = m.position();
            let size = m.size();
            Some(MonInfo {
                name: m.name().unwrap_or_default(),
                left: pos.x,
                top: pos.y,
                width: i32::try_from(size.width).unwrap_or(i32::MAX),
                height: i32::try_from(size.height).unwrap_or(i32::MAX),
                primary: true,
                hmonitor: 0,
            })
        })
        .flatten()
}

/// Use the desktop work area for windowed mode only. Taskbars can occupy any
/// edge, including the top or left, which changes the origin as well.
#[cfg(windows)]
fn work_area(mut mon: MonInfo) -> MonInfo {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};
    // SAFETY: The handle came from monitor enumeration. GetMonitorInfoW
    // validates it and writes the initialized, correctly sized structure.
    unsafe {
        let mut info: MONITORINFO = std::mem::zeroed();
        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if GetMonitorInfoW(mon.hmonitor as HMONITOR, &mut info) != 0 {
            let r = info.rcWork;
            mon.left = r.left;
            mon.top = r.top;
            mon.width = r.right - r.left;
            mon.height = r.bottom - r.top;
        }
    }
    mon
}

/// Winit stores a physical minimum. Refresh it before a programmatic resize
/// or scale change, even if Slint's logical constraints haven't changed.
pub fn sync_minimum(app: &AppWindow, size: PhysicalSize, scale: f32) {
    use slint::winit_030::winit::dpi;
    let (w, h) = minimum_size(size.height > size.width);
    let scale = scale.min(fit_scale(size.width as f32, size.height as f32));
    let _ = app.window().with_winit_window(|window| {
        window.set_min_inner_size(Some(dpi::PhysicalSize::new(
            (w * scale).round() as u32,
            (h * scale).round() as u32,
        )));
    });
}

fn place_windowed(app: &AppWindow, mon: MonInfo) {
    #[cfg(windows)]
    let mon = work_area(mon);
    let scale = app.window().scale_factor().max(0.1);
    let (phys_w, phys_h) = compute_windowed_size(mon.width, mon.height, scale);
    // Slint sets the client size but positions the outer frame.
    let (frame_w, frame_h) = app
        .window()
        .with_winit_window(|window| {
            let outer = window.outer_size();
            let inner = window.inner_size();
            (
                outer.width.saturating_sub(inner.width) as i32,
                outer.height.saturating_sub(inner.height) as i32,
            )
        })
        .unwrap_or_default();
    let phys_w = phys_w.min((mon.width - frame_w).max(1));
    let phys_h = phys_h.min((mon.height - frame_h).max(1));
    let size = PhysicalSize::new(phys_w as u32, phys_h as u32);
    sync_minimum(app, size, scale);
    app.window().set_size(size);
    let x = mon.left + (mon.width - phys_w - frame_w) / 2;
    let y = mon.top + (mon.height - phys_h - frame_h) / 2;
    app.window().set_position(PhysicalPosition::new(x, y));
}
