//! Borderless fullscreen vs windowed mode.
//!
//! Keep `PREFERRED_*` / `MIN_*` in sync with `app.slint` preferred-* and min-*.

use crate::monitor::MonInfo;
use crate::AppWindow;
use marquee_core::window_math::compute_windowed_size;
use slint::{ComponentHandle, PhysicalPosition, PhysicalSize};

/// Sync `viewport-w` / `viewport-h` on the Slint root from the native window (logical px).
pub fn sync_viewport(app: &AppWindow) {
    let sz = app.window().size();
    let scale = app.window().scale_factor().max(0.1);
    app.set_viewport_w((sz.width as f32 / scale).round() as i32);
    app.set_viewport_h((sz.height as f32 / scale).round() as i32);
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
        if let Some(mon) = target_monitor(app) {
            app.window()
                .set_position(PhysicalPosition::new(mon.left, mon.top));
        }
        app.window().set_fullscreen(true);
        defer_viewport_sync(app);
        return;
    }

    app.window().set_fullscreen(false);
    let aw = app.as_weak();
    let _ = slint::invoke_from_event_loop(move || {
        let Some(app) = aw.upgrade() else { return };
        if let Some(mon) = target_monitor(&app) {
            place_windowed(&app, &mon);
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

/// Elsewhere there is no monitor enumeration of our own; winit knows the
/// window's monitor (else the primary one). `None` before the native window
/// exists, and on Wayland, which gives a client neither its position nor
/// (until it is mapped) its monitor: the window then keeps the size Slint
/// gave it and the compositor places it.
#[cfg(not(windows))]
fn target_monitor(app: &AppWindow) -> Option<MonInfo> {
    use slint::winit_030::WinitWindowAccessor;
    app.window()
        .with_winit_window(|w| {
            let m = w.current_monitor().or_else(|| w.primary_monitor())?;
            let pos = m.position();
            let size = m.size();
            Some(MonInfo {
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

fn place_windowed(app: &AppWindow, mon: &MonInfo) {
    let scale = app.window().scale_factor().max(0.1);
    let (phys_w, phys_h) = compute_windowed_size(mon.width, mon.height, scale);

    app.window()
        .set_size(PhysicalSize::new(phys_w as u32, phys_h as u32));
    let x = mon.left + (mon.width - phys_w) / 2;
    let y = mon.top + (mon.height - phys_h) / 2;
    app.window().set_position(PhysicalPosition::new(x, y));
    defer_viewport_sync(app);
}
