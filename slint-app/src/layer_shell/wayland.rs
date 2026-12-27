//! The launcher's own Wayland connection for the second screen: outputs,
//! touch and pointer input, and the layer surface.
//!
//! Separate from winit's, whose event queue can't be shared. All of it is used
//! on the UI thread except [`watch`], which only sleeps in `poll` and says when
//! there is something to read.

use super::logic::{choose_scale, Axis, Scale};
use crate::monitor::MonInfo;
use crate::window_mode::linux::matching_monitor;
use rustix::event::{poll, PollFd, PollFlags};
use slint::winit_030::winit::event::TouchPhase;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use wayland_client::backend::WaylandError;
use wayland_client::protocol::{
    wl_callback, wl_compositor, wl_output, wl_pointer, wl_region, wl_registry, wl_seat, wl_shm,
    wl_surface, wl_touch,
};
use wayland_client::{
    delegate_noop, Connection, Dispatch, DispatchError, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1 as shape_device, wp_cursor_shape_manager_v1 as shape_manager,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1 as fraction_manager, wp_fractional_scale_v1 as fraction,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as layer_shell, zwlr_layer_surface_v1 as layer_surface,
};

/// What compositors list the surface as.
const NAMESPACE: &str = "marquee-launcher-second-screen";

/// Something that happened to the surface. Handled after the queue has been
/// dispatched, so that a handler is free to replace or drop the surface.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Event {
    Configure {
        serial: u32,
        /// In surface units, 0 where the compositor leaves it to us.
        size: (u32, u32),
    },
    Closed,
    Rescaled,
    /// Time for the frame after the one with this number.
    Frame(u32),
    Touch {
        id: i32,
        phase: TouchPhase,
        at: (f64, f64),
    },
    PointerMoved((f64, f64)),
    PointerButton {
        code: u32,
        pressed: bool,
        at: (f64, f64),
    },
    PointerAxis {
        axis: Axis,
        at: (f64, f64),
    },
    PointerLeft,
}

struct Output {
    /// Its name in the registry: unique, and what tells it is gone.
    global: u32,
    proxy: wl_output::WlOutput,
    name: String,
    position: (i32, i32),
    /// As the panel has it, not turned.
    mode: (i32, i32),
    /// By 90 or 270 degrees.
    turned: bool,
    scale: i32,
}

impl Output {
    /// The mode the way up it is seen.
    fn size(&self) -> (i32, i32) {
        let (width, height) = self.mode;
        if self.turned {
            (height, width)
        } else {
            (width, height)
        }
    }
}

struct Seat {
    global: u32,
    proxy: wl_seat::WlSeat,
    touch: Option<wl_touch::WlTouch>,
    pointer: Option<Pointer>,
}

struct Pointer {
    proxy: wl_pointer::WlPointer,
    shape: Option<shape_device::WpCursorShapeDeviceV1>,
}

/// The objects a compositor offers once.
#[derive(Default)]
struct Globals {
    compositor: Option<wl_compositor::WlCompositor>,
    layer_shell: Option<layer_shell::ZwlrLayerShellV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    fractions: Option<fraction_manager::WpFractionalScaleManagerV1>,
    shapes: Option<shape_manager::WpCursorShapeManagerV1>,
    shm: Option<wl_shm::WlShm>,
}

#[derive(Default)]
struct State {
    globals: Globals,
    outputs: Vec<Output>,
    seats: Vec<Seat>,
    /// Goes up with every surface opened or dropped. Events carry the one they
    /// were meant for, so a late one can't reach the surface's replacement.
    generation: u32,
    surface: Option<wl_surface::WlSurface>,
    /// The output it is on.
    output: Option<u32>,
    events: Vec<(u32, Event)>,
    fractional: Option<u32>,
    preferred: Option<i32>,
    /// Where each finger was last: lifting one doesn't say.
    fingers: HashMap<i32, (f64, f64)>,
    /// None while the pointer is elsewhere.
    pointer: Option<(f64, f64)>,
    axis: Axis,
    cursor: Option<(wayland_cursor::CursorTheme, wl_surface::WlSurface)>,
}

impl State {
    fn push(&mut self, event: Event) {
        self.events.push((self.generation, event));
    }

    fn push_for(&mut self, generation: u32, event: Event) {
        if generation == self.generation {
            self.push(event);
        }
    }

    fn is_ours(&self, surface: &wl_surface::WlSurface) -> bool {
        self.surface.as_ref() == Some(surface)
    }

    fn forget_surface(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.surface = None;
        self.output = None;
        self.fractional = None;
        self.preferred = None;
        self.fingers.clear();
        self.pointer = None;
        self.axis = Axis::default();
    }

    fn drop_touch(&mut self, seat: usize) {
        if let Some(touch) = self.seats[seat].touch.take() {
            if touch.version() >= 3 {
                touch.release();
            }
            self.cancel_touches();
        }
    }

    fn cancel_touches(&mut self) {
        if !self.fingers.is_empty() {
            self.fingers.clear();
            self.push(Event::Touch {
                id: 0,
                phase: TouchPhase::Cancelled,
                at: (0.0, 0.0),
            });
        }
    }

    fn drop_pointer(&mut self, seat: usize) {
        if let Some(pointer) = self.seats[seat].pointer.take() {
            if let Some(shape) = pointer.shape {
                shape.destroy();
            }
            if pointer.proxy.version() >= 3 {
                pointer.proxy.release();
            }
            self.pointer_left();
        }
    }

    fn pointer_left(&mut self) {
        self.axis = Axis::default();
        if self.pointer.take().is_some() {
            self.push(Event::PointerLeft);
        }
    }

    fn scrolled(&mut self) {
        let axis = std::mem::take(&mut self.axis);
        if let Some(at) = self.pointer.filter(|_| axis != Axis::default()) {
            self.push(Event::PointerAxis { axis, at });
        }
    }

    /// Entering a surface leaves the cursor undefined until it is set.
    fn show_cursor(
        &mut self,
        pointer: &wl_pointer::WlPointer,
        serial: u32,
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let shape = self
            .seats
            .iter()
            .filter_map(|s| s.pointer.as_ref())
            .find(|p| p.proxy == *pointer)
            .and_then(|p| p.shape.as_ref());
        if let Some(shape) = shape {
            shape.set_shape(serial, shape_device::Shape::Default);
            return;
        }
        if self.cursor.is_none() {
            let (Some(shm), Some(compositor)) = (&self.globals.shm, &self.globals.compositor)
            else {
                return;
            };
            let size = std::env::var("XCURSOR_SIZE")
                .ok()
                .and_then(|s| s.parse().ok())
                .filter(|&n| n > 0)
                .unwrap_or(24);
            let Ok(theme) = wayland_cursor::CursorTheme::load(conn, shm.clone(), size) else {
                return;
            };
            self.cursor = Some((theme, compositor.create_surface(qh, CursorSurface)));
        }
        let Some((theme, surface)) = &mut self.cursor else {
            return;
        };
        for name in ["default", "left_ptr"] {
            let Some(cursor) = theme.get_cursor(name) else {
                continue;
            };
            let image = &cursor[0];
            let (width, height) = image.dimensions();
            let (x, y) = image.hotspot();
            pointer.set_cursor(serial, Some(surface), x as i32, y as i32);
            surface.attach(Some(image), 0, 0);
            surface.damage(0, 0, width as i32, height as i32);
            surface.commit();
            return;
        }
    }
}

/// The layer surface and the objects that hang on it. The EGL surface made
/// from it has to be gone before this is dropped.
pub(super) struct Surface {
    /// Registry name of the output it is on.
    pub(super) output: u32,
    generation: u32,
    surface: wl_surface::WlSurface,
    layer: layer_surface::ZwlrLayerSurfaceV1,
    viewport: Option<wp_viewport::WpViewport>,
    fraction: Option<fraction::WpFractionalScaleV1>,
    qh: QueueHandle<State>,
}

impl Surface {
    pub(super) fn wl_surface(&self) -> &wl_surface::WlSurface {
        &self.surface
    }

    /// Takes effect with the next frame, like [`Self::set_size`].
    pub(super) fn ack(&self, serial: u32) {
        self.layer.ack_configure(serial);
    }

    pub(super) fn set_size(&self, size: (u32, u32), scale: Scale) {
        let coord = |v: u32| i32::try_from(v).unwrap_or(i32::MAX);
        let whole = match scale {
            Scale::Whole(n) => coord(n),
            Scale::Fractional(_) => 1,
        };
        if self.surface.version() >= 3 {
            self.surface.set_buffer_scale(whole);
        }
        if let Some(viewport) = &self.viewport {
            match scale {
                Scale::Whole(_) => viewport.set_destination(-1, -1),
                Scale::Fractional(_) => viewport.set_destination(coord(size.0), coord(size.1)),
            }
        }
    }

    /// Asks to be told when to draw again. That goes out with the next commit.
    pub(super) fn frame_requester(&self) -> impl Fn(u32) + 'static {
        let (surface, qh, generation) = (self.surface.clone(), self.qh.clone(), self.generation);
        move |frame| {
            surface.frame(&qh, FrameAsked { generation, frame });
        }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if let Some(fraction) = &self.fraction {
            fraction.destroy();
        }
        if let Some(viewport) = &self.viewport {
            viewport.destroy();
        }
        self.layer.destroy();
        self.surface.destroy();
    }
}

pub(super) struct Session {
    conn: Connection,
    queue: RefCell<EventQueue<State>>,
    qh: QueueHandle<State>,
    state: RefCell<State>,
    /// To the thread in [`watch`].
    watcher: RefCell<Option<UnixStream>>,
    flush_blocked: Cell<bool>,
}

impl Session {
    /// Fails with the reason when the compositor can't do this.
    pub(super) fn connect() -> Result<Self, String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        Self::new(conn)
    }

    pub(super) fn new(conn: Connection) -> Result<Self, String> {
        let mut queue = conn.new_event_queue();
        let qh = queue.handle();
        let mut state = State::default();
        conn.display().get_registry(&qh, ());
        // The globals, then what the outputs and seats among them report.
        for _ in 0..2 {
            queue.roundtrip(&mut state).map_err(|e| e.to_string())?;
        }
        if state.globals.compositor.is_none() {
            return Err("the compositor has no wl_compositor".into());
        }
        if state.globals.layer_shell.is_none() {
            return Err("the compositor has no zwlr_layer_shell_v1".into());
        }
        Ok(Self {
            conn,
            queue: RefCell::new(queue),
            qh,
            state: RefCell::new(state),
            watcher: RefCell::new(None),
            flush_blocked: Cell::new(false),
        })
    }

    pub(super) fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Registry name of the output that is this monitor, by the same rules as
    /// a winit window finds its own.
    pub(super) fn find_output(&self, monitor: &MonInfo) -> Option<u32> {
        let state = self.state.borrow();
        // KScreen gives a turned monitor's size as it is seen, hyprctl and
        // wlr-randr as the panel has it.
        let sizes = state
            .outputs
            .iter()
            .flat_map(|o| [(o, o.size()), (o, o.mode)]);
        matching_monitor(monitor, sizes, |(o, size)| {
            let px = |v: i32| u32::try_from(v).unwrap_or(0);
            let (x, y) = o.position;
            (
                o.name.clone(),
                x.saturating_mul(o.scale),
                y.saturating_mul(o.scale),
                px(size.0),
                px(size.1),
            )
        })
        .map(|(o, _)| o.global)
    }

    pub(super) fn has_output(&self, global: u32) -> bool {
        let state = self.state.borrow();
        state.outputs.iter().any(|o| o.global == global)
    }

    /// Size of an output in surface units, for a compositor that doesn't say
    /// how large the surface should be.
    pub(super) fn output_size(&self, global: u32) -> (u32, u32) {
        let state = self.state.borrow();
        let output = state.outputs.iter().find(|o| o.global == global);
        let units = |v: i32, scale: i32| u32::try_from(v / scale.max(1)).unwrap_or(0).max(1);
        output.map_or((1, 1), |o| {
            let (width, height) = o.size();
            (units(width, o.scale), units(height, o.scale))
        })
    }

    /// Scale of the surface that is open on `global`.
    pub(super) fn scale(&self, global: u32) -> Scale {
        let state = self.state.borrow();
        let output = state.outputs.iter().find(|o| o.global == global);
        let buffer_scale = state.surface.as_ref().is_some_and(|s| s.version() >= 3);
        choose_scale(
            state.fractional,
            state.preferred.filter(|_| buffer_scale),
            output.filter(|_| buffer_scale).map_or(1, |o| o.scale),
        )
    }

    /// Open the surface on an output. It has no size, and may not be drawn to,
    /// until the first [`Event::Configure`].
    pub(super) fn open(&self, output: u32) -> Option<Surface> {
        let mut state = self.state.borrow_mut();
        state.forget_surface();
        let generation = state.generation;
        let globals = &state.globals;
        let proxy = &state.outputs.iter().find(|o| o.global == output)?.proxy;
        let compositor = globals.compositor.as_ref()?;
        let surface = compositor.create_surface(&self.qh, generation);
        // Fractions are only any use with a viewport to show them through.
        let (viewport, fraction) = match (&globals.viewporter, &globals.fractions) {
            (Some(viewporter), Some(fractions)) => (
                Some(viewporter.get_viewport(&surface, &self.qh, ())),
                Some(fractions.get_fractional_scale(&surface, &self.qh, generation)),
            ),
            _ => (None, None),
        };
        let layer = globals.layer_shell.as_ref()?.get_layer_surface(
            &surface,
            Some(proxy),
            // Over the desktop and its panels, under lock screens and overlays.
            layer_shell::Layer::Top,
            NAMESPACE.into(),
            &self.qh,
            generation,
        );
        layer.set_size(0, 0);
        layer.set_anchor(
            layer_surface::Anchor::Top
                | layer_surface::Anchor::Bottom
                | layer_surface::Anchor::Left
                | layer_surface::Anchor::Right,
        );
        // Ignore the space panels reserve: the whole output is ours.
        layer.set_exclusive_zone(-1);
        // The point of it all: no tap or click here takes the keyboard.
        layer.set_keyboard_interactivity(layer_surface::KeyboardInteractivity::None);
        // The window is opaque whatever blending leaves in the alpha channel.
        let region = compositor.create_region(&self.qh, ());
        region.add(0, 0, i32::MAX, i32::MAX);
        surface.set_opaque_region(Some(&region));
        region.destroy();
        surface.commit();
        state.surface = Some(surface.clone());
        state.output = Some(output);
        drop(state);
        self.flush();
        Some(Surface {
            output,
            generation,
            surface,
            layer,
            viewport,
            fraction,
            qh: self.qh.clone(),
        })
    }

    /// Take the surface down. Nothing it was still sent is delivered.
    pub(super) fn close(&self, surface: Surface) {
        self.state.borrow_mut().forget_surface();
        drop(surface);
        self.flush();
    }

    /// Whether an event is for the surface that is open now.
    pub(super) fn is_current(&self, generation: u32) -> bool {
        self.state.borrow().generation == generation
    }

    /// Send what is queued. If the compositor isn't reading, the watcher waits
    /// for room and [`Self::poll`] tries again.
    pub(super) fn flush(&self) {
        // Any other error is final and comes up again in `poll`.
        if matches!(self.conn.flush(), Err(e) if would_block(&e))
            && !self.flush_blocked.replace(true)
        {
            self.tell_watcher(WANT_WRITE);
        }
    }

    /// Read and dispatch what has arrived, without waiting. EGL reads the same
    /// socket when it swaps buffers, so this is also called after drawing.
    pub(super) fn poll(&self) -> Result<Vec<(u32, Event)>, String> {
        let mut queue = self.queue.borrow_mut();
        let mut state = self.state.borrow_mut();
        let backend = self.conn.backend();
        let guard = loop {
            // The queue keeps this error to itself, and on a dead connection
            // never empties.
            backend.dispatch_inner_queue().map_err(|e| e.to_string())?;
            queue.dispatch_pending(&mut state).map_err(describe)?;
            if let Some(guard) = self.conn.prepare_read() {
                break guard;
            }
        };
        self.flush_blocked.set(false);
        self.flush();
        match guard.read() {
            Err(e) if !would_block(&e) => return Err(e.to_string()),
            _ => queue.dispatch_pending(&mut state).map_err(describe)?,
        };
        // Answers to what was just dispatched, such as the cursor.
        self.flush();
        Ok(std::mem::take(&mut state.events))
    }

    /// Have `ready` called, on another thread, whenever [`Self::poll`] is worth
    /// calling. Not again until [`Self::handled`].
    pub(super) fn watch(&self, ready: impl Fn() -> bool + Send + 'static) -> std::io::Result<()> {
        let (ours, theirs) = UnixStream::pair()?;
        let conn = self.conn.clone();
        std::thread::Builder::new()
            .name("second-screen".into())
            .spawn(move || watch(&conn, theirs, ready))?;
        *self.watcher.borrow_mut() = Some(ours);
        Ok(())
    }

    /// The last `ready` has been dealt with.
    pub(super) fn handled(&self) {
        self.tell_watcher(HANDLED);
    }

    fn tell_watcher(&self, what: u8) {
        if let Some(watcher) = &*self.watcher.borrow() {
            // It only stops listening when the event loop is gone.
            let _ = (&*watcher).write_all(&[what]);
        }
    }
}

fn would_block(error: &WaylandError) -> bool {
    matches!(error, WaylandError::Io(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

fn describe(error: DispatchError) -> String {
    error.to_string()
}

const HANDLED: u8 = b'h';
const WANT_WRITE: u8 = b'w';

/// Sleep until the socket can be read, or written if a flush got stuck, and
/// call `ready` once. The reading itself is left to the UI thread, where EGL
/// reads too. Ends when `ready` returns false or the session is dropped.
fn watch(conn: &Connection, mut control: UnixStream, ready: impl Fn() -> bool) {
    let backend = conn.backend();
    let socket = backend.poll_fd();
    let mut reading = true;
    let mut writing = false;
    loop {
        let mut wanted = PollFlags::empty();
        wanted.set(PollFlags::IN, reading);
        wanted.set(PollFlags::OUT, writing);
        let mut fds = vec![PollFd::new(&control, PollFlags::IN)];
        // A closed socket reports itself whatever is asked for: leave it out
        // while the last call is still being dealt with.
        if !wanted.is_empty() {
            fds.push(PollFd::new(&socket, wanted));
        }
        match poll(&mut fds, None) {
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => {
                log::error!(target: "second-screen", "waiting for Wayland events: {e}");
                return;
            }
            Ok(_) => {}
        }
        let told = !fds[0].revents().is_empty();
        let arrived = fds.get(1).is_some_and(|fd| !fd.revents().is_empty());
        drop(fds);
        if told {
            let mut message = [0; 16];
            match control.read(&mut message) {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    reading |= message[..n].contains(&HANDLED);
                    writing |= message[..n].contains(&WANT_WRITE);
                }
            }
        }
        if arrived {
            reading = false;
            writing = false;
            if !ready() {
                return;
            }
        }
    }
}

/// Marks the cursor's own surface, whose events mean nothing here.
struct CursorSurface;

/// What a frame callback is for.
struct FrameAsked {
    generation: u32,
    frame: u32,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                let globals = &mut state.globals;
                match interface.as_str() {
                    "wl_compositor" => {
                        globals.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                    }
                    "zwlr_layer_shell_v1" => {
                        globals.layer_shell = Some(registry.bind(name, version.min(4), qh, ()));
                    }
                    "wp_viewporter" => globals.viewporter = Some(registry.bind(name, 1, qh, ())),
                    "wp_fractional_scale_manager_v1" => {
                        globals.fractions = Some(registry.bind(name, 1, qh, ()));
                    }
                    "wp_cursor_shape_manager_v1" => {
                        globals.shapes = Some(registry.bind(name, 1, qh, ()));
                    }
                    "wl_shm" => globals.shm = Some(registry.bind(name, 1, qh, ())),
                    "wl_output" => state.outputs.push(Output {
                        global: name,
                        proxy: registry.bind(name, version.min(4), qh, name),
                        name: String::new(),
                        position: (0, 0),
                        mode: (0, 0),
                        turned: false,
                        scale: 1,
                    }),
                    "wl_seat" => state.seats.push(Seat {
                        global: name,
                        proxy: registry.bind(name, version.min(8), qh, name),
                        touch: None,
                        pointer: None,
                    }),
                    _ => {}
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(i) = state.outputs.iter().position(|o| o.global == name) {
                    let output = state.outputs.remove(i);
                    if output.proxy.version() >= 3 {
                        output.proxy.release();
                    }
                }
                if let Some(i) = state.seats.iter().position(|s| s.global == name) {
                    state.drop_touch(i);
                    state.drop_pointer(i);
                    let seat = state.seats.remove(i);
                    if seat.proxy.version() >= 5 {
                        seat.proxy.release();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        global: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(output) = state.outputs.iter_mut().find(|o| o.global == *global) else {
            return;
        };
        match event {
            wl_output::Event::Geometry {
                x, y, transform, ..
            } => {
                use wl_output::Transform as T;
                output.position = (x, y);
                output.turned = matches!(
                    transform,
                    WEnum::Value(T::_90 | T::_270 | T::Flipped90 | T::Flipped270)
                );
            }
            wl_output::Event::Mode {
                flags: WEnum::Value(flags),
                width,
                height,
                ..
            } if flags.contains(wl_output::Mode::Current) => output.mode = (width, height),
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Scale { factor } => {
                output.scale = factor.max(1);
                if state.output == Some(*global) {
                    state.push(Event::Rescaled);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_seat::WlSeat,
        event: wl_seat::Event,
        global: &u32,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(can),
        } = event
        else {
            return;
        };
        let Some(i) = state.seats.iter().position(|s| s.global == *global) else {
            return;
        };
        // The keyboard is left alone: it belongs to the game.
        if !can.contains(wl_seat::Capability::Touch) {
            state.drop_touch(i);
        } else if state.seats[i].touch.is_none() {
            let touch = state.seats[i].proxy.get_touch(qh, ());
            state.seats[i].touch = Some(touch);
        }
        if !can.contains(wl_seat::Capability::Pointer) {
            state.drop_pointer(i);
        } else if state.seats[i].pointer.is_none() {
            let proxy = state.seats[i].proxy.get_pointer(qh, ());
            let shapes = state.globals.shapes.as_ref();
            let shape = shapes.map(|s| s.get_pointer(&proxy, qh, ()));
            state.seats[i].pointer = Some(Pointer { proxy, shape });
        }
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_touch::WlTouch,
        event: wl_touch::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let (id, phase, at) = match event {
            wl_touch::Event::Down {
                id, surface, x, y, ..
            } if state.is_ours(&surface) => {
                state.fingers.insert(id, (x, y));
                (id, TouchPhase::Started, (x, y))
            }
            // Only fingers that came down on this surface count.
            wl_touch::Event::Motion { id, x, y, .. } => {
                let Some(at) = state.fingers.get_mut(&id) else {
                    return;
                };
                *at = (x, y);
                (id, TouchPhase::Moved, (x, y))
            }
            wl_touch::Event::Up { id, .. } => {
                let Some(at) = state.fingers.remove(&id) else {
                    return;
                };
                (id, TouchPhase::Ended, at)
            }
            wl_touch::Event::Cancel => {
                state.cancel_touches();
                return;
            }
            _ => return,
        };
        state.push(Event::Touch { id, phase, at });
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        conn: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        // Which way an axis goes, for both kinds of delta.
        fn add<T: std::ops::AddAssign>(
            total: &mut (T, T),
            axis: WEnum<wl_pointer::Axis>,
            value: T,
        ) {
            match axis {
                WEnum::Value(wl_pointer::Axis::HorizontalScroll) => total.0 += value,
                WEnum::Value(wl_pointer::Axis::VerticalScroll) => total.1 += value,
                _ => {}
            }
        }
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface,
                surface_x,
                surface_y,
            } if state.is_ours(&surface) => {
                state.show_cursor(pointer, serial, conn, qh);
                state.pointer = Some((surface_x, surface_y));
                state.push(Event::PointerMoved((surface_x, surface_y)));
            }
            wl_pointer::Event::Leave { surface, .. } if state.is_ours(&surface) => {
                state.pointer_left();
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } if state.pointer.is_some() => {
                state.pointer = Some((surface_x, surface_y));
                state.push(Event::PointerMoved((surface_x, surface_y)));
            }
            wl_pointer::Event::Button {
                button,
                state: WEnum::Value(pressed),
                ..
            } => {
                if let Some(at) = state.pointer {
                    state.push(Event::PointerButton {
                        code: button,
                        pressed: pressed == wl_pointer::ButtonState::Pressed,
                        at,
                    });
                }
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                add(&mut state.axis.pixels, axis, value);
                // Older pointers don't group their events.
                if pointer.version() < 5 {
                    state.scrolled();
                }
            }
            wl_pointer::Event::AxisDiscrete { axis, discrete } => {
                add(&mut state.axis.steps, axis, discrete.saturating_mul(120));
            }
            wl_pointer::Event::AxisValue120 { axis, value120 } => {
                add(&mut state.axis.steps, axis, value120);
            }
            wl_pointer::Event::Frame => state.scrolled(),
            _ => {}
        }
    }
}

impl Dispatch<layer_surface::ZwlrLayerSurfaceV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &layer_surface::ZwlrLayerSurfaceV1,
        event: layer_surface::Event,
        generation: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            layer_surface::Event::Configure {
                serial,
                width,
                height,
            } => state.push_for(
                *generation,
                Event::Configure {
                    serial,
                    size: (width, height),
                },
            ),
            layer_surface::Event::Closed => state.push_for(*generation, Event::Closed),
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        generation: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_surface::Event::PreferredBufferScale { factor } = event {
            if *generation == state.generation {
                state.preferred = Some(factor);
                state.push(Event::Rescaled);
            }
        }
    }
}

impl Dispatch<fraction::WpFractionalScaleV1, u32> for State {
    fn event(
        state: &mut Self,
        _: &fraction::WpFractionalScaleV1,
        event: fraction::Event,
        generation: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let fraction::Event::PreferredScale { scale } = event {
            if *generation == state.generation {
                state.fractional = Some(scale);
                state.push(Event::Rescaled);
            }
        }
    }
}

impl Dispatch<wl_callback::WlCallback, FrameAsked> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        asked: &FrameAsked,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.push_for(asked.generation, Event::Frame(asked.frame));
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_region::WlRegion);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore layer_shell::ZwlrLayerShellV1);
delegate_noop!(State: ignore wp_viewporter::WpViewporter);
delegate_noop!(State: ignore wp_viewport::WpViewport);
delegate_noop!(State: ignore fraction_manager::WpFractionalScaleManagerV1);
delegate_noop!(State: ignore shape_manager::WpCursorShapeManagerV1);
delegate_noop!(State: ignore shape_device::WpCursorShapeDeviceV1);

impl Dispatch<wl_surface::WlSurface, CursorSurface> for State {
    fn event(
        _: &mut Self,
        _: &wl_surface::WlSurface,
        _: wl_surface::Event,
        _: &CursorSurface,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
