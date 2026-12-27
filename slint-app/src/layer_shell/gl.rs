//! OpenGL ES on the layer surface, through EGL loaded at run time by glutin,
//! the way Slint's winit backend sets it up for its own windows.

use super::logic::better_config;
use glutin::api::egl::config::Config;
use glutin::api::egl::context::{NotCurrentContext, PossiblyCurrentContext};
use glutin::api::egl::display::Display;
use glutin::api::egl::surface::Surface;
use glutin::config::ConfigTemplateBuilder;
use glutin::context::{ContextApi, ContextAttributesBuilder, Version};
use glutin::display::GetGlDisplay;
use glutin::prelude::*;
use glutin::surface::{SurfaceAttributesBuilder, SwapInterval, WindowSurface};
use i_slint_renderer_femtovg::opengl::OpenGLInterface;
use raw_window_handle::{
    RawDisplayHandle, RawWindowHandle, WaylandDisplayHandle, WaylandWindowHandle,
};
use std::cell::RefCell;
use std::ffi::{c_void, CStr};
use std::num::NonZeroU32;
use std::ptr::NonNull;
use std::rc::Rc;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Proxy};

type GlError = Box<dyn std::error::Error + Send + Sync>;

fn step(what: &str) -> impl Fn(glutin::error::Error) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// The EGL display of a connection and the pixel format to draw in.
pub(super) struct Egl {
    display: Display,
    config: Config,
}

impl Egl {
    /// Goes as far as creating a context, so that a system which can't draw
    /// this way says so before there is a window to replace.
    pub(super) fn new(conn: &Connection) -> Result<Self, String> {
        let display = NonNull::new(conn.backend().display_ptr().cast::<c_void>())
            .ok_or("the Wayland connection has no libwayland display")?;
        let handle = RawDisplayHandle::Wayland(WaylandDisplayHandle::new(display));
        // SAFETY: The pointer is a live wl_display, and stays one: the session
        // that owns the connection is never dropped once EGL has seen it.
        let display = unsafe { Display::new(handle) }.map_err(step("EGL display"))?;
        // SAFETY: The template names no native window, so there is no handle in
        // it that could be invalid.
        let configs = unsafe { display.find_configs(ConfigTemplateBuilder::new().build()) }
            .map_err(step("EGL configs"))?;
        let traits = |c: &Config| (c.num_samples(), c.supports_transparency().unwrap_or(false));
        let config = configs
            .reduce(|best, config| {
                if better_config(traits(&config), traits(&best)) {
                    config
                } else {
                    best
                }
            })
            .ok_or("EGL offers no config for windows")?;
        let egl = Self { display, config };
        drop(egl.context()?);
        Ok(egl)
    }

    /// OpenGL ES 2, or whatever the driver has, as in Slint's winit backend.
    fn context(&self) -> Result<NotCurrentContext, String> {
        let gles = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::Gles(Some(Version::new(2, 0))))
            .build(None);
        let any = ContextAttributesBuilder::new().build(None);
        // SAFETY: The attributes hold no window handle, and the config is from
        // this same display.
        let create = |a| unsafe { self.display.create_context(&self.config, a) };
        create(&gles)
            .or_else(|_| create(&any))
            .map_err(step("EGL context"))
    }

    /// Everything needed to draw on `surface`, made current. `presenting` runs
    /// right before each frame is committed.
    ///
    /// The result has to be [`Target::release`]d before `surface` is destroyed.
    pub(super) fn target(
        &self,
        surface: &WlSurface,
        (width, height): (u32, u32),
        presenting: impl Fn() + 'static,
    ) -> Result<Target, String> {
        let size = |v: u32| NonZeroU32::new(v).ok_or("empty surface");
        let window = NonNull::new(surface.id().as_ptr().cast::<c_void>())
            .ok_or("the Wayland surface is gone")?;
        let window = RawWindowHandle::Wayland(WaylandWindowHandle::new(window));
        let attributes = SurfaceAttributesBuilder::<WindowSurface>::new().build(
            window,
            size(width)?,
            size(height)?,
        );
        // SAFETY: The handle is a live wl_surface of the display's connection.
        // The caller releases the target before it destroys the surface.
        let surface = unsafe {
            self.display
                .create_window_surface(&self.config, &attributes)
        }
        .map_err(step("EGL surface"))?;
        let context = self
            .context()?
            .make_current(&surface)
            .map_err(step("EGL make current"))?;
        // Frame callbacks set the pace. With an interval, swapping would block
        // the whole launcher for as long as the display is asleep.
        if let Err(e) = surface.set_swap_interval(&context, SwapInterval::DontWait) {
            log::warn!(target: "second-screen", "EGL swap interval: {e}");
        }
        Ok(Target(Rc::new(Inner {
            parts: RefCell::new(Some(Parts { surface, context })),
            presenting: Box::new(presenting),
        })))
    }
}

/// Dropped in this order: the surface before the context.
struct Parts {
    surface: Surface<WindowSurface>,
    context: PossiblyCurrentContext,
}

struct Inner {
    parts: RefCell<Option<Parts>>,
    presenting: Box<dyn Fn()>,
}

/// Shared between the renderer, which draws with it, and the window, which has
/// to be sure it is gone before the Wayland surface goes.
#[derive(Clone)]
pub(super) struct Target(Rc<Inner>);

impl Target {
    pub(super) fn release(&self) {
        if let Some(parts) = self.0.parts.take() {
            // EGL keeps a current surface alive after it is destroyed. If it is
            // the main window's that is current, leave that be.
            if parts.context.is_current() {
                if let Err(e) = parts.context.make_not_current_in_place() {
                    log::warn!(target: "second-screen", "EGL release: {e}");
                }
            }
        }
    }

    pub(super) fn resize_to(&self, (width, height): (u32, u32)) -> Result<(), GlError> {
        match (NonZeroU32::new(width), NonZeroU32::new(height)) {
            (Some(width), Some(height)) => self.resize(width, height),
            _ => Err("empty surface".into()),
        }
    }

    fn with<T>(&self, f: impl FnOnce(&Parts) -> Result<T, GlError>) -> Result<T, GlError> {
        match &*self.0.parts.borrow() {
            Some(parts) => f(parts),
            None => Err("the second screen's surface is gone".into()),
        }
    }
}

// SAFETY: get_proc_address only hands out what eglGetProcAddress returned, and
// libEGL is never unloaded.
unsafe impl OpenGLInterface for Target {
    fn ensure_current(&self) -> Result<(), GlError> {
        self.with(|p| {
            if !p.context.is_current() {
                p.context.make_current(&p.surface)?;
            }
            Ok(())
        })
    }

    fn swap_buffers(&self) -> Result<(), GlError> {
        (self.0.presenting)();
        self.with(|p| Ok(p.surface.swap_buffers(&p.context)?))
    }

    fn resize(&self, width: NonZeroU32, height: NonZeroU32) -> Result<(), GlError> {
        self.ensure_current()?;
        self.with(|p| {
            p.surface.resize(&p.context, width, height);
            Ok(())
        })
    }

    fn get_proc_address(&self, name: &CStr) -> *const c_void {
        self.with(|p| Ok(p.context.display().get_proc_address(name)))
            .unwrap_or(std::ptr::null())
    }
}
