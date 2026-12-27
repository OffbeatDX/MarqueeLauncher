//! The Slint window behind the second screen while it is a layer surface.

use super::gl::{Egl, Target};
use super::logic::{
    gives_up, next_step, pointer_button, to_slint, Closes, Pacer, Reopen, Scale, Step, COOLDOWN,
};
use super::wayland::{Event, Session, Surface};
use crate::monitor::MonInfo;
use i_slint_core::window::WindowAdapterInternal;
use i_slint_core::InternalToken;
use i_slint_renderer_femtovg::{
    FemtoVGOpenGLRenderer, FemtoVGOpenGLRendererExt, FemtoVGRendererExt,
};
use slint::platform::{Renderer, WindowAdapter, WindowEvent};
use slint::winit_030::winit::event::TouchPhase;
use slint::{LogicalPosition, PhysicalSize, PlatformError};
use std::cell::{Cell, OnceCell, RefCell};
use std::mem::ManuallyDrop;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

/// One finger, in Slint's logical pixels.
pub(crate) type TouchHandler = dyn Fn(u32, TouchPhase, f32, f32);

/// What the compositor and the graphics driver have been found capable of.
struct Backend {
    session: Session,
    egl: Egl,
}

thread_local! {
    /// Looked for once. None if this desktop can't do it, or once it failed.
    static BACKEND: OnceCell<Option<Rc<Backend>>> = const { OnceCell::new() };
    static BROKEN: Cell<bool> = const { Cell::new(false) };
    /// The window events go to. There is one second screen.
    static CURRENT: RefCell<Weak<LayerShellWindow>> = const { RefCell::new(Weak::new()) };
}

fn start_backend(session: Session) -> Result<Rc<Backend>, String> {
    let egl = match Egl::new(session.connection()) {
        Ok(egl) => egl,
        Err(why) => {
            // The driver may hold on to the connection after a failure, too.
            std::mem::forget(session);
            return Err(why);
        }
    };
    let backend = Rc::new(Backend { session, egl });
    // EGL displays outlive every surface and are never torn down, so neither
    // is the connection: this reference is not given back.
    std::mem::forget(backend.clone());
    backend
        .session
        .watch(|| slint::invoke_from_event_loop(events_arrived).is_ok())
        .map_err(|e| e.to_string())?;
    Ok(backend)
}

fn backend() -> Option<Rc<Backend>> {
    if BROKEN.get() {
        return None;
    }
    BACKEND.with(|b| {
        b.get_or_init(|| {
            Session::connect()
                .and_then(start_backend)
                .inspect_err(|why| {
                    log::info!(
                        target: "second-screen",
                        "no layer surface ({why}); using a regular window, which can take focus"
                    );
                })
                .ok()
        })
        .clone()
    })
}

/// Use this connection instead of the desktop's.
#[cfg(test)]
pub(super) fn use_session(session: Session) -> Result<(), String> {
    let backend = start_backend(session)?;
    BACKEND.with(|b| b.set(Some(backend)).map_err(|_| "already started".into()))
}

/// Runs on the UI thread for each wake-up of the watcher.
fn events_arrived() {
    let Some(backend) = BACKEND.with(|b| b.get().cloned().flatten()) else {
        return;
    };
    // Also with no window: the connection has to be read regardless.
    match CURRENT.with_borrow(Weak::upgrade) {
        Some(window) => window.dispatch(),
        None => {
            if let Err(e) = backend.session.poll() {
                log::error!(target: "second-screen", "Wayland connection lost: {e}");
                BROKEN.set(true);
                return;
            }
        }
    }
    // A broken connection stays readable. Leave the watcher asleep.
    if !BROKEN.get() {
        backend.session.handled();
    }
}

fn draw_queued() {
    if let Some(window) = CURRENT.with_borrow(Weak::upgrade) {
        window.draw();
    }
}

/// A surface that is up, and how large.
struct Live {
    /// Before `surface`: EGL's side goes first.
    target: Option<Target>,
    surface: Surface,
    /// In surface units.
    size: (u32, u32),
}

pub(crate) struct LayerShellWindow {
    me: Weak<Self>,
    window: slint::Window,
    renderer: ManuallyDrop<FemtoVGOpenGLRenderer>,
    renderer_tainted: Cell<bool>,
    backend: Rc<Backend>,
    visible: Cell<bool>,
    monitor: RefCell<Option<MonInfo>>,
    /// Whether the chosen monitor has ever been found, and since when it isn't.
    ever_matched: Cell<bool>,
    missing_since: Cell<Option<Instant>>,
    closes: RefCell<Closes>,
    live: RefCell<Option<Live>>,
    size: Cell<PhysicalSize>,
    pacer: Rc<RefCell<Pacer>>,
    touch: RefCell<Option<Rc<TouchHandler>>>,
    failed: Cell<bool>,
    dispatching: Cell<bool>,
}

impl LayerShellWindow {
    /// None if this desktop can't have one, for the caller to use winit.
    pub(super) fn create() -> Option<Rc<Self>> {
        let backend = backend()?;
        let window = Rc::new_cyclic(|me: &Weak<Self>| Self {
            me: me.clone(),
            window: slint::Window::new(me.clone()),
            renderer: ManuallyDrop::new(FemtoVGOpenGLRenderer::new_suspended()),
            renderer_tainted: Cell::new(false),
            backend,
            visible: Cell::new(false),
            monitor: RefCell::new(None),
            ever_matched: Cell::new(false),
            missing_since: Cell::new(None),
            closes: RefCell::default(),
            live: RefCell::new(None),
            size: Cell::new(PhysicalSize::default()),
            pacer: Rc::default(),
            touch: RefCell::new(None),
            failed: Cell::new(false),
            dispatching: Cell::new(false),
        });
        CURRENT.set(Rc::downgrade(&window));
        log::info!(target: "second-screen", "using a layer surface that never takes the keyboard");
        Some(window)
    }

    /// Run `f` on the layer window behind a Slint window, if that is what it is.
    pub(super) fn with<T>(window: &slint::Window, f: impl FnOnce(&Self) -> T) -> Option<T> {
        let adapter = i_slint_core::window::WindowInner::from_pub(window).window_adapter();
        let internal = adapter.internal(InternalToken)?;
        (internal as &dyn std::any::Any)
            .downcast_ref::<Self>()
            .map(f)
    }

    /// Choose the monitor, now and for the next `show`. True once the surface
    /// is on it. Called regularly, which also brings back a surface whose
    /// monitor was gone for a while.
    pub(super) fn place(&self, monitor: &MonInfo) -> bool {
        let size = |v: i32| u32::try_from(v).unwrap_or(1).max(1);
        if self.live.borrow().is_none() {
            // Close enough to lay the window out until it is configured.
            self.size
                .set(PhysicalSize::new(size(monitor.width), size(monitor.height)));
        }
        *self.monitor.borrow_mut() = Some(monitor.clone());
        self.settle()
    }

    pub(super) fn on_touch(&self, handler: Rc<TouchHandler>) {
        *self.touch.borrow_mut() = Some(handler);
    }

    pub(super) fn has_failed(&self) -> bool {
        self.failed.get()
    }

    /// Get the surface to where it should be, or to be gone.
    fn settle(&self) -> bool {
        if self.failed.get() {
            return false;
        }
        let session = &self.backend.session;
        let monitor = self.monitor.borrow().clone();
        let wanted = monitor.as_ref().and_then(|m| session.find_output(m));
        let current = self.live.borrow().as_ref().map(|l| l.surface.output);
        let step = next_step(self.visible.get(), current, wanted);
        match step {
            Step::Keep => {}
            Step::Destroy => self.take_down(),
            Step::Create(output) | Step::Move(output) => {
                let reopen = self.closes.borrow().reopen(output, Instant::now());
                match reopen {
                    Reopen::Now => {}
                    Reopen::Later => return false,
                    Reopen::Never(why) => {
                        self.fail(why);
                        return false;
                    }
                }
                self.take_down();
                if self.failed.get() {
                    return false;
                }
                let Some(surface) = session.open(output) else {
                    return false;
                };
                *self.live.borrow_mut() = Some(Live {
                    target: None,
                    surface,
                    size: (0, 0),
                });
            }
            Step::Wait if monitor.is_some() => {
                let since = self.missing_since.get().unwrap_or_else(Instant::now);
                self.missing_since.set(Some(since));
                if gives_up(self.ever_matched.get(), since.elapsed()) {
                    self.fail("its monitor matches no Wayland output");
                }
                return false;
            }
            Step::Wait => return false,
        }
        self.missing_since.set(None);
        if wanted.is_some() {
            self.ever_matched.set(true);
        }
        wanted.is_some()
    }

    fn take_down(&self) {
        if self.destroy_surface() {
            // Fingers and pointer won't be heard of again.
            self.touched(0, TouchPhase::Cancelled, 0.0, 0.0);
            self.send(WindowEvent::PointerExited);
        }
    }

    /// First what the renderer holds, then EGL's side, then Wayland's. False
    /// if there was no surface.
    fn destroy_surface(&self) -> bool {
        let Some(live) = self.live.take() else {
            return false;
        };
        self.pacer.borrow_mut().reset();
        let mut clear_err = None;
        if let Some(target) = &live.target {
            if let Err(e) = self.renderer.clear_graphics_context() {
                // Its textures can't be freed without its context, and must
                // not be freed in another window's or a new surface's context:
                // skip dropping the renderer and fall back to a regular window.
                log::warn!(target: "second-screen", "leaking graphics resources: {e}");
                self.renderer_tainted.set(true);
                clear_err = Some(e.to_string());
            }
            target.release();
        }
        self.backend.session.close(live.surface);
        if let Some(err) = clear_err {
            self.fail(&format!("couldn't clear graphics context: {err}"));
        }
        true
    }

    /// Give up on layer surfaces for good. second_screen.rs notices and makes
    /// a winit window instead.
    fn fail(&self, why: &str) {
        if self.failed.replace(true) {
            return;
        }
        log::error!(
            target: "second-screen",
            "layer surface failed ({why}); going back to a regular window"
        );
        BROKEN.set(true);
        self.take_down();
    }

    fn send(&self, event: WindowEvent) {
        if let Err(e) = self.window.dispatch_event_with_result(event) {
            self.fail(&e.to_string());
        }
    }

    fn touched(&self, id: u32, phase: TouchPhase, x: f32, y: f32) {
        let handler = self.touch.borrow().clone();
        if let Some(handler) = handler {
            handler(id, phase, x, y);
        }
    }

    /// Deal with everything that has arrived. Drawing reads the socket too, so
    /// go on until there is nothing left.
    fn dispatch(&self) {
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        // A handler that ends up here again leaves its events to the loop below.
        if self.dispatching.replace(true) {
            return;
        }
        let _guard = Reset(&self.dispatching);
        while !self.failed.get() {
            let events = match self.backend.session.poll() {
                Ok(events) => events,
                Err(e) => {
                    self.fail(&format!("Wayland connection lost: {e}"));
                    break;
                }
            };
            self.check_output();
            if events.is_empty() {
                break;
            }
            for (generation, event) in events {
                // An earlier event may have replaced the surface.
                if self.backend.session.is_current(generation) {
                    self.handle(event);
                }
            }
        }
    }

    fn check_output(&self) {
        let output = self.live.borrow().as_ref().map(|l| l.surface.output);
        if output.is_some_and(|o| !self.backend.session.has_output(o)) {
            log::info!(target: "second-screen", "its monitor is gone");
            self.take_down();
        }
    }

    /// Surface coordinates in Slint's.
    fn at(&self, at: (f64, f64)) -> (f32, f32) {
        let surface = self.live.borrow().as_ref().map_or((0, 0), |l| l.size);
        let size = self.size.get();
        to_slint(
            at,
            surface,
            (size.width, size.height),
            self.window.scale_factor(),
        )
    }

    fn handle(&self, event: Event) {
        let position = |at| {
            let (x, y) = self.at(at);
            LogicalPosition::new(x, y)
        };
        match event {
            Event::Configure { serial, size } => self.configure(serial, size),
            Event::Rescaled => {
                if self.resize() && self.pacer.borrow_mut().request() {
                    self.draw();
                }
            }
            Event::Closed => self.closed(),
            Event::Frame(frame) => {
                slint::platform::update_timers_and_animations();
                let animating = self.window.has_active_animations();
                if self.pacer.borrow_mut().frame_done(frame, animating) {
                    // Straight away: this is the moment the compositor chose.
                    self.draw();
                }
            }
            Event::Touch { id, phase, at } => {
                let (x, y) = self.at(at);
                // An opaque number, as in winit's.
                self.touched(id as u32, phase, x, y);
            }
            Event::PointerMoved(at) => self.send(WindowEvent::PointerMoved {
                position: position(at),
            }),
            Event::PointerButton { code, pressed, at } => {
                let (position, button) = (position(at), pointer_button(code));
                self.send(if pressed {
                    WindowEvent::PointerPressed { position, button }
                } else {
                    WindowEvent::PointerReleased { position, button }
                });
            }
            Event::PointerAxis { axis, at } => {
                if let Some((delta_x, delta_y)) = axis.delta() {
                    self.send(WindowEvent::PointerScrolled {
                        position: position(at),
                        delta_x,
                        delta_y,
                    });
                }
            }
            Event::PointerLeft => self.send(WindowEvent::PointerExited),
        }
    }

    fn configure(&self, serial: u32, (width, height): (u32, u32)) {
        {
            let mut live = self.live.borrow_mut();
            let Some(live) = &mut *live else {
                return;
            };
            live.surface.ack(serial);
            let whole = self.backend.session.output_size(live.surface.output);
            let or = |v: u32, whole: u32| if v == 0 { whole } else { v };
            live.size = (or(width, whole.0), or(height, whole.1));
        }
        // Acknowledged, resized and drawn in one commit.
        if self.resize() {
            self.pacer.borrow_mut().configured();
            self.draw();
        }
    }

    /// Bring buffer, renderer and Slint in line with the surface's size and
    /// scale. False if there is no surface to draw on.
    fn resize(&self) -> bool {
        let (buffer, slint_scale) = {
            let mut live = self.live.borrow_mut();
            // Scales are also announced before there is a size.
            let Some(live) = live.as_mut().filter(|l| l.size.0 > 0) else {
                return false;
            };
            let scale = self.backend.session.scale(live.surface.output);
            live.surface.set_size(live.size, scale);
            (scale.buffer(live.size), scale_override(scale))
        };
        let size = PhysicalSize::new(buffer.0, buffer.1);
        self.size.set(size);
        if let Err(e) = self.ensure_target(buffer) {
            self.fail(&e);
            return false;
        }
        #[allow(clippy::float_cmp)] // An exact repeat is what is looked for.
        if self.window.scale_factor() != slint_scale {
            self.send(WindowEvent::ScaleFactorChanged {
                scale_factor: slint_scale,
            });
        }
        self.send(WindowEvent::Resized {
            size: size.to_logical(slint_scale),
        });
        // Slint gets there through logical pixels and may lose one on the way.
        let target = self.live.borrow().as_ref().and_then(|l| l.target.clone());
        if let Some(Err(e)) = target.map(|t| t.resize_to(buffer)) {
            self.fail(&e.to_string());
        }
        self.live.borrow().is_some()
    }

    fn ensure_target(&self, buffer: (u32, u32)) -> Result<(), String> {
        let target = {
            let mut live = self.live.borrow_mut();
            let Some(live) = live.as_mut().filter(|l| l.target.is_none()) else {
                return Ok(());
            };
            let request_frame = live.surface.frame_requester();
            let pacer = self.pacer.clone();
            let target = self
                .backend
                .egl
                .target(live.surface.wl_surface(), buffer, move || {
                    request_frame(pacer.borrow_mut().presented());
                })?;
            live.target = Some(target.clone());
            target
        };
        self.renderer
            .set_opengl_context(target)
            .map_err(|e| e.to_string())
    }

    fn draw(&self) {
        // Slint's event loop only does this after the callback we run in, and
        // animations would be drawn where they were at the last wake-up. First
        // of all here: a timer may take the surface away.
        slint::platform::update_timers_and_animations();
        if !self.pacer.borrow_mut().begin() {
            return;
        }
        if let Err(e) = self.renderer.render() {
            self.fail(&e.to_string());
            return;
        }
        self.backend.session.flush();
        // EGL may have read our events along with its own. Nothing else would
        // say so: the socket is empty.
        self.dispatch();
    }

    /// The compositor took the surface away. It is never a request to exit:
    /// see [`Closes`].
    fn closed(&self) {
        let (output, configured) = match &*self.live.borrow() {
            Some(live) => (live.surface.output, live.size.0 > 0),
            None => return,
        };
        log::info!(target: "second-screen", "the compositor closed the layer surface");
        // Before anything that could ask for a new one.
        let now = Instant::now();
        self.closes.borrow_mut().add(output, configured, now);
        self.take_down();
        let me = self.me.clone();
        // Slint counts in milliseconds and could be back a little early.
        slint::Timer::single_shot(COOLDOWN + Duration::from_millis(20), move || {
            if let Some(me) = me.upgrade() {
                me.settle();
            }
        });
    }
}

/// SLINT_SCALE_FACTOR, which Slint's winit backend honours too.
fn scale_override(scale: Scale) -> f32 {
    std::env::var("SLINT_SCALE_FACTOR")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|s: &f32| s.is_finite() && *s > 0.0)
        .unwrap_or_else(|| scale.factor())
}

impl Drop for LayerShellWindow {
    fn drop(&mut self) {
        // Slint can't be sent events any more.
        self.destroy_surface();
        if !self.renderer_tainted.get() {
            // SAFETY: `self.renderer` is dropped at most once, here in `Drop`,
            // and is never accessed again after `drop` returns.
            unsafe { ManuallyDrop::drop(&mut self.renderer) };
        }
    }
}

impl WindowAdapter for LayerShellWindow {
    fn window(&self) -> &slint::Window {
        &self.window
    }

    fn set_visible(&self, visible: bool) -> Result<(), PlatformError> {
        self.visible.set(visible);
        self.settle();
        if !visible {
            // The next show may be for another monitor.
            self.monitor.take();
            self.missing_since.set(None);
        }
        Ok(())
    }

    fn size(&self) -> PhysicalSize {
        self.size.get()
    }

    fn request_redraw(&self) {
        // Not from here: Slint may be in the middle of changing properties.
        if self.pacer.borrow_mut().request() {
            let _ = slint::invoke_from_event_loop(draw_queued);
        }
    }

    fn renderer(&self) -> &dyn Renderer {
        &*self.renderer
    }

    fn internal(&self, _: InternalToken) -> Option<&dyn WindowAdapterInternal> {
        Some(self)
    }
}

/// Only to be found again by [`LayerShellWindow::with`]. The defaults suit a
/// window without focus: popups are drawn inside it, and there is no input
/// method, menu bar or frame to look after.
impl WindowAdapterInternal for LayerShellWindow {}
