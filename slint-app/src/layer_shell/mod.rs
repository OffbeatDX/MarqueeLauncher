//! The second screen as a Wayland layer surface, so that touching it never
//! takes the keyboard from the game: what `WS_EX_NOACTIVATE` does on Windows.
//!
//! An ordinary Wayland window can't refuse focus. A zwlr_layer_shell_v1 surface
//! can (KWin, Hyprland and the wlroots compositors have it), but winit doesn't
//! make those. So Slint runs on [`LauncherPlatform`], which is its own winit
//! backend except that the marquee gets a window from this module:
//!
//! - `wayland.rs`: a second Wayland connection with outputs, input and surface
//! - `gl.rs`: EGL for Slint's FemtoVG renderer
//! - `adapter.rs`: the Slint window on top of the two
//! - `logic.rs`: the decisions they take
//!
//! Where a layer surface isn't possible (GNOME, or if anything here fails), the
//! marquee is a winit window as before, and [`has_failed`] tells
//! wiring/second_screen.rs to make a new one. X11 is in x11_focus.rs.

mod adapter;
mod gl;
mod logic;
#[cfg(test)]
mod tests;
mod wayland;

use crate::monitor::MonInfo;
use adapter::LayerShellWindow;
use i_slint_backend_winit::Backend;
use i_slint_core::{InternalToken, SlintContextWeak};
use slint::platform::{Clipboard, EventLoopProxy, Platform, SetPlatformError, WindowAdapter};
use slint::winit_030::winit::event::TouchPhase;
use slint::PlatformError;
use std::cell::Cell;
use std::ops::ControlFlow;
use std::rc::Rc;
use std::time::Duration;

thread_local! {
    /// The next window Slint asks for is the marquee's.
    static WANTED: Cell<bool> = const { Cell::new(false) };
}

/// Slint's winit backend, with a different window for the marquee.
struct LauncherPlatform<P> {
    inner: P,
}

/// Has to come before the first window. Only for Wayland: elsewhere Slint picks
/// its backend as always, and so it does with SLINT_BACKEND set. There is no
/// WINIT_UNIX_BACKEND to look at: winit dropped it in 0.29 and takes Wayland
/// whenever WAYLAND_DISPLAY is set, which is what `is_wayland` goes by.
pub(crate) fn install_platform() -> Result<(), PlatformError> {
    if !wants_platform(
        crate::window_mode::is_wayland(),
        std::env::var_os("SLINT_BACKEND").is_some_and(|b| !b.is_empty()),
    ) {
        return Ok(());
    }
    let inner = Backend::new()?;
    match slint::platform::set_platform(Box::new(LauncherPlatform { inner })) {
        // Someone chose one before us: the marquee is an ordinary window there.
        Ok(()) | Err(SetPlatformError::AlreadySet) => Ok(()),
        Err(e) => Err(PlatformError::Other(e.to_string())),
    }
}

fn wants_platform(wayland: bool, backend_chosen: bool) -> bool {
    wayland && !backend_chosen
}

/// Create the marquee window with `create`. It gets a layer surface if the
/// platform above is installed and the desktop has them.
pub(crate) fn for_marquee<T>(create: impl FnOnce() -> T) -> T {
    WANTED.set(true);
    let window = create();
    // Another platform, such as the tests', doesn't ask.
    WANTED.set(false);
    window
}

/// Whether the window is a layer surface, now or once it is shown.
pub(crate) fn is_layered(window: &slint::Window) -> bool {
    LayerShellWindow::with(window, |_| ()).is_some()
}

/// Put a layered window on a monitor, now or when it is shown. True once it is
/// there. To be called again and again: monitors come and go.
pub(crate) fn place(window: &slint::Window, monitor: &MonInfo) -> bool {
    LayerShellWindow::with(window, |w| w.place(monitor)).unwrap_or(false)
}

/// The layer surface broke down. The next marquee window will be winit's.
pub(crate) fn has_failed(window: &slint::Window) -> bool {
    LayerShellWindow::with(window, LayerShellWindow::has_failed).unwrap_or(false)
}

/// Send a layered window's touches here, in logical pixels, rather than to
/// Slint. False if the window isn't one.
pub(crate) fn on_touch(
    window: &slint::Window,
    handler: impl Fn(u32, TouchPhase, f32, f32) + 'static,
) -> bool {
    LayerShellWindow::with(window, |w| w.on_touch(Rc::new(handler))).is_some()
}

impl<P: Platform> LauncherPlatform<P> {
    fn window(
        &self,
        layered: impl FnOnce() -> Option<Rc<dyn WindowAdapter>>,
    ) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        if WANTED.take() {
            if let Some(window) = layered() {
                return Ok(window);
            }
        }
        self.inner.create_window_adapter()
    }
}

impl<P: Platform> Platform for LauncherPlatform<P> {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        self.window(|| LayerShellWindow::create().map(|w| w as _))
    }

    fn run_event_loop(&self) -> Result<(), PlatformError> {
        self.inner.run_event_loop()
    }

    fn process_events(
        &self,
        timeout: Option<Duration>,
        token: InternalToken,
    ) -> Result<ControlFlow<()>, PlatformError> {
        self.inner.process_events(timeout, token)
    }

    // The winit backend follows the desktop's colours and settings from here.
    fn bind_context(&self, context: SlintContextWeak, token: InternalToken) {
        self.inner.bind_context(context, token);
    }

    fn new_event_loop_proxy(&self) -> Option<Box<dyn EventLoopProxy>> {
        self.inner.new_event_loop_proxy()
    }

    fn duration_since_start(&self) -> Duration {
        self.inner.duration_since_start()
    }

    fn click_interval(&self) -> Duration {
        self.inner.click_interval()
    }

    fn cursor_flash_cycle(&self) -> Duration {
        self.inner.cursor_flash_cycle()
    }

    fn set_clipboard_text(&self, text: &str, clipboard: Clipboard) {
        self.inner.set_clipboard_text(text, clipboard);
    }

    fn clipboard_text(&self, clipboard: Clipboard) -> Option<String> {
        self.inner.clipboard_text(clipboard)
    }

    fn debug_log(&self, arguments: std::fmt::Arguments) {
        self.inner.debug_log(arguments);
    }

    fn open_url(&self, url: &str) -> Result<(), PlatformError> {
        self.inner.open_url(url)
    }
}
