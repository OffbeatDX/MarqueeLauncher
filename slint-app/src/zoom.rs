//! Interface size: a uniform zoom of the main window.
//!
//! Apply the monitor's OS scale times the requested zoom, capped by the
//! actual client area so a small window still fits the compact layout.
//! The second-screen window keeps its monitor's scale.
//!
//! Windows resets the scale factor when the window's DPI changes (moving it to
//! another monitor, changing display scaling); [`keep`] notices on the next
//! frame and re-applies.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

use marquee_core::window_math::fit_scale;
use slint::{ComponentHandle, PhysicalSize};

use crate::AppWindow;
pub use marquee_core::zoom::{index_of, labels, zoom_for, CHOICES};

static DIRTY: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// The setting currently applied (0 = Auto), and the factor it produced.
    static SETTING: Cell<u32> = const { Cell::new(0) };
    static APPLIED: Cell<f32> = const { Cell::new(0.0) };
}

/// Note that the window moved or resized, so [`keep`] re-checks the monitor's
/// dimensions on the next frame (even when two monitors share the same DPI and
/// Windows doesn't fire a DPI change). Returns `true` when flipping from clean
/// to dirty so callers request at most one redraw per frame.
pub fn mark_dirty() -> bool {
    !DIRTY.swap(true, Ordering::Relaxed)
}

fn client_scale(setting: u32, os_scale: f32, mon_w: f32, mon_h: f32, size: PhysicalSize) -> f32 {
    let desired = os_scale * zoom_for(setting, mon_w / os_scale, mon_h / os_scale);
    desired.min(fit_scale(size.width as f32, size.height as f32))
}

/// Apply the interface-size setting to the main window. Before the native
/// window exists this only records the setting; [`keep`] finishes the job.
pub fn apply(app: &AppWindow, setting: u32) {
    SETTING.with(|s| s.set(setting));
    let Some((os_scale, mon_w, mon_h)) = monitor_metrics(app) else {
        return;
    };
    let window = app.window();
    let size = window.size();
    if size.width == 0 || size.height == 0 || window.is_minimized() {
        return;
    }
    DIRTY.store(false, Ordering::Relaxed);
    let factor = client_scale(setting, os_scale, mon_w, mon_h, size);
    let previous = APPLIED.with(|a| a.replace(factor));
    let needs_scale = (window.scale_factor() - factor).abs() > 0.001;
    // On a DPI change the backend may already have applied this scale,
    // while the physical minimum still belongs to the previous monitor.
    if !window.is_fullscreen() && (needs_scale || (previous - factor).abs() > 0.001) {
        crate::window_mode::sync_minimum(app, size, factor);
    }
    if needs_scale {
        window.dispatch_event(slint::platform::WindowEvent::ScaleFactorChanged {
            scale_factor: factor,
        });
        // The scale change alone keeps the old logical size, so the layout
        // would shrink into a corner of the unchanged window. Re-announce the
        // window's physical size in the new logical units.
        window.dispatch_event(slint::platform::WindowEvent::Resized {
            size: size.to_logical(factor),
        });
        crate::window_mode::defer_viewport_sync(app);
    }
}

/// Called every frame. Applies the zoom once the native window exists (the
/// winit backend only creates it when the event loop starts, so the call at
/// startup can come too early), re-applies after Windows reset the scale
/// factor on a DPI change, and re-evaluates after a move/resize (which can
/// move the window onto a same-DPI monitor with different resolution).
pub fn keep(app: &AppWindow) {
    let dirty = DIRTY.swap(false, Ordering::Relaxed);
    let applied = APPLIED.with(|a| a.get());
    if dirty || applied == 0.0 || (app.window().scale_factor() - applied).abs() > 0.001 {
        apply(app, SETTING.with(|s| s.get()));
    }
}

/// Windows' scale for the main window's monitor, and that monitor's size in
/// physical pixels.
#[cfg(windows)]
fn monitor_metrics(_app: &AppWindow) -> Option<(f32, f32, f32)> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
    let hwnd = crate::touchbridge::find_window(crate::touchbridge::MAIN_WINDOW_TITLE);
    if hwnd.is_null() {
        return None;
    }
    // SAFETY: hwnd is the launcher's own live window, and MonitorFromWindow
    // with MONITOR_DEFAULTTONEAREST always returns a monitor. MONITORINFO is
    // plain data with cbSize set as required; GetMonitorInfoW writes it while
    // borrowed, and it is read only after that succeeds.
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi: MONITORINFO = std::mem::zeroed();
        mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if dpi == 0 || GetMonitorInfoW(mon, &mut mi) == 0 {
            return None;
        }
        let r = mi.rcMonitor;
        Some((
            dpi as f32 / 96.0,
            (r.right - r.left) as f32,
            (r.bottom - r.top) as f32,
        ))
    }
}

/// The same from winit: the window's monitor (else the primary one), its
/// scale factor (the desktop's, or `WINIT_X11_SCALE_FACTOR`) and physical
/// size. `None` until the native window exists and knows its monitor;
/// [`keep`] retries each frame until then.
#[cfg(not(windows))]
fn monitor_metrics(app: &AppWindow) -> Option<(f32, f32, f32)> {
    use slint::winit_030::WinitWindowAccessor;
    app.window()
        .with_winit_window(|w| {
            let m = w.current_monitor().or_else(|| w.primary_monitor())?;
            let size = m.size();
            let scale = m.scale_factor() as f32;
            (scale > 0.0 && size.width > 0 && size.height > 0).then_some((
                scale,
                size.width as f32,
                size.height as f32,
            ))
        })
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_area_caps_zoom_independently_of_the_monitor() {
        let client = PhysicalSize::new(1824, 984);
        let scale = client_scale(0, 2.0, 1920.0, 1080.0, client);
        assert_eq!(scale, 984.0 / 540.0);
        let normal = PhysicalSize::new(1280, 720);
        assert_eq!(client_scale(0, 1.0, 1920.0, 1080.0, normal), 1.0);
        assert_eq!(
            client_scale(200, 1.0, 3840.0, 2160.0, normal),
            1280.0 / 960.0
        );
        let portrait = PhysicalSize::new(720, 1280);
        assert_eq!(client_scale(0, 1.5, 1080.0, 1920.0, portrait), 1.0);
    }

    #[test]
    fn mark_dirty_coalesces_until_cleared() {
        DIRTY.store(false, Ordering::Relaxed);
        assert!(mark_dirty());
        assert!(!mark_dirty());
        assert!(DIRTY.swap(false, Ordering::Relaxed));
        assert!(mark_dirty());
        DIRTY.store(false, Ordering::Relaxed);
    }
}
