//! Just enough of a compositor to talk to: a thread in the test process on one
//! end of a socket pair. No display server is involved.

use std::fs::File;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::sync::{mpsc, Arc};
use std::time::Duration;
use wayland_protocols::wp::fractional_scale::v1::server::{
    wp_fractional_scale_manager_v1 as fraction_manager, wp_fractional_scale_v1 as fraction,
};
use wayland_protocols::wp::viewporter::server::{wp_viewport, wp_viewporter};
use wayland_protocols_wlr::layer_shell::v1::server::{
    zwlr_layer_shell_v1 as layer_shell, zwlr_layer_surface_v1 as layer_surface,
};
use wayland_server::backend::{ClientData, GlobalId};
use wayland_server::protocol::{
    wl_buffer, wl_callback, wl_compositor, wl_output, wl_pointer, wl_region, wl_seat, wl_shm,
    wl_shm_pool, wl_surface, wl_touch,
};
use wayland_server::{
    Client, DataInit, Dispatch, Display, DisplayHandle, GlobalDispatch, New, Resource,
};

pub(super) use wayland_server::protocol::wl_output::Transform;

/// Name, position, mode, scale and which way up.
pub(super) type OutputSpec = (&'static str, (i32, i32), (i32, i32), i32, Transform);

/// What the client has made of its layer surface.
pub(super) struct Role {
    surface: wl_surface::WlSurface,
    layer: layer_surface::ZwlrLayerSurfaceV1,
    pub(super) output: String,
    pub(super) layer_kind: layer_shell::Layer,
    pub(super) anchor: u32,
    pub(super) zone: i32,
    pub(super) keyboard: Option<layer_surface::KeyboardInteractivity>,
    pub(super) acked: Option<u32>,
}

#[derive(Clone, Default)]
pub(super) struct Frame {
    pub(super) size: (i32, i32),
    /// BGRX, tightly packed.
    pub(super) pixels: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Server {
    outputs: Vec<(OutputSpec, GlobalId, Vec<wl_output::WlOutput>)>,
    pub(super) role: Option<Role>,
    pub(super) commits: u32,
    pub(super) buffer_scale: i32,
    pub(super) destination: Option<(i32, i32)>,
    pub(super) keyboard_asked_for: bool,
    pub(super) frame: Option<Frame>,
    pub(super) frames: u32,
    attached: Option<wl_buffer::WlBuffer>,
    callbacks: Vec<wl_callback::WlCallback>,
    touch: Option<wl_touch::WlTouch>,
    pointer: Option<wl_pointer::WlPointer>,
    fraction: Option<fraction::WpFractionalScaleV1>,
    serial: u32,
}

impl Server {
    fn serial(&mut self) -> u32 {
        self.serial += 1;
        self.serial
    }

    fn role(&self) -> &Role {
        self.role.as_ref().expect("no layer surface")
    }

    pub(super) fn configure(&mut self, width: u32, height: u32) -> u32 {
        let serial = self.serial();
        self.role().layer.configure(serial, width, height);
        serial
    }

    pub(super) fn close(&mut self) {
        self.role().layer.closed();
    }

    pub(super) fn preferred_scale(&mut self, scale: u32) {
        let fraction = self.fraction.as_ref().expect("no fractional scale");
        fraction.preferred_scale(scale);
    }

    /// Say it is time for the next frame. How many callbacks were waiting.
    pub(super) fn finish_frame(&mut self) -> usize {
        let done = std::mem::take(&mut self.callbacks);
        for callback in &done {
            callback.done(0);
        }
        done.len()
    }

    /// The same for the longest waiting callback alone.
    pub(super) fn finish_oldest_frame(&mut self) {
        self.callbacks.remove(0).done(0);
    }

    pub(super) fn rescale(&mut self, name: &str, scale: i32) {
        let output = self.outputs.iter().find(|o| o.0 .0 == name).unwrap();
        for output in &output.2 {
            output.scale(scale);
            output.done();
        }
    }

    pub(super) fn touch_down(&mut self, id: i32, x: f64, y: f64) {
        let serial = self.serial();
        let surface = &self.role().surface;
        let touch = self.touch.as_ref().expect("no wl_touch");
        touch.down(serial, 0, surface, id, x, y);
        touch.frame();
    }

    pub(super) fn touch_motion(&mut self, id: i32, x: f64, y: f64) {
        let touch = self.touch.as_ref().expect("no wl_touch");
        touch.motion(0, id, x, y);
        touch.frame();
    }

    pub(super) fn touch_up(&mut self, id: i32) {
        let serial = self.serial();
        let touch = self.touch.as_ref().expect("no wl_touch");
        touch.up(serial, 0, id);
        touch.frame();
    }

    pub(super) fn touch_cancel(&mut self) {
        self.touch.as_ref().expect("no wl_touch").cancel();
    }

    pub(super) fn pointer_enter(&mut self, x: f64, y: f64) {
        let serial = self.serial();
        let surface = &self.role().surface;
        let pointer = self.pointer.as_ref().expect("no wl_pointer");
        pointer.enter(serial, surface, x, y);
        pointer.frame();
    }

    pub(super) fn pointer_click(&mut self, button: u32) {
        let serial = self.serial();
        let pointer = self.pointer.as_ref().expect("no wl_pointer");
        for state in [
            wl_pointer::ButtonState::Pressed,
            wl_pointer::ButtonState::Released,
        ] {
            pointer.button(serial, 0, button, state);
            pointer.frame();
        }
    }

    pub(super) fn pointer_wheel(&mut self, value: f64, value120: i32) {
        let pointer = self.pointer.as_ref().expect("no wl_pointer");
        let axis = wl_pointer::Axis::VerticalScroll;
        pointer.axis_value120(axis, value120);
        pointer.axis(0, axis, value);
        pointer.frame();
    }

    pub(super) fn pointer_leave(&mut self) {
        let serial = self.serial();
        let surface = &self.role().surface;
        let pointer = self.pointer.as_ref().expect("no wl_pointer");
        pointer.leave(serial, surface);
        pointer.frame();
    }

    pub(super) fn plug(&mut self, handle: &DisplayHandle, spec: OutputSpec) {
        let global = handle.create_global::<Self, wl_output::WlOutput, _>(4, spec);
        self.outputs.push((spec, global, Vec::new()));
    }

    pub(super) fn unplug(&mut self, handle: &DisplayHandle, name: &str) {
        let i = self.outputs.iter().position(|o| o.0 .0 == name).unwrap();
        let (_, global, _) = self.outputs.remove(i);
        handle.disable_global::<Self>(global);
    }
}

type Job = Box<dyn FnOnce(&mut Server, &DisplayHandle) + Send>;

/// The compositor thread. Ends when this is dropped.
pub(super) struct Compositor {
    jobs: mpsc::Sender<Job>,
}

impl Compositor {
    /// Also returns the client's end of the socket.
    pub(super) fn start(outputs: &[OutputSpec], layers: bool) -> (Self, UnixStream) {
        let (theirs, ours) = UnixStream::pair().unwrap();
        let (jobs, incoming) = mpsc::channel::<Job>();
        let outputs = outputs.to_vec();
        std::thread::spawn(move || {
            let mut display = Display::<Server>::new().unwrap();
            let mut handle = display.handle();
            let mut server = Server::default();
            handle.create_global::<Server, wl_compositor::WlCompositor, _>(6, ());
            handle.create_global::<Server, wl_shm::WlShm, _>(1, ());
            handle.create_global::<Server, wl_seat::WlSeat, _>(8, ());
            handle.create_global::<Server, wp_viewporter::WpViewporter, _>(1, ());
            handle.create_global::<Server, fraction_manager::WpFractionalScaleManagerV1, _>(1, ());
            if layers {
                handle.create_global::<Server, layer_shell::ZwlrLayerShellV1, _>(4, ());
            }
            for spec in outputs {
                server.plug(&handle, spec);
            }
            handle.insert_client(ours, Arc::new(NoData)).unwrap();
            loop {
                display.dispatch_clients(&mut server).unwrap();
                display.flush_clients().unwrap();
                match incoming.recv_timeout(Duration::from_millis(1)) {
                    Ok(job) => {
                        // Judge the client by everything it has sent so far.
                        display.dispatch_clients(&mut server).unwrap();
                        job(&mut server, &handle);
                        display.flush_clients().unwrap();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        (Self { jobs }, theirs)
    }

    /// Run something in the compositor and wait for it. What it sends is on
    /// its way to the client by the next call at the latest.
    pub(super) fn run<T: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Server, &DisplayHandle) -> T + Send + 'static,
    ) -> T {
        let (reply, result) = mpsc::channel();
        self.jobs
            .send(Box::new(move |server, handle| {
                let _ = reply.send(job(server, handle));
            }))
            .unwrap();
        result.recv().expect("the compositor panicked")
    }
}

struct NoData;
impl ClientData for NoData {}

/// Globals that only have to be there.
macro_rules! plain_global {
    ($($interface:ty),* $(,)?) => {$(
        impl GlobalDispatch<$interface, ()> for Server {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                resource: New<$interface>,
                (): &(),
                init: &mut DataInit<'_, Self>,
            ) {
                init.init(resource, ());
            }
        }
    )*};
}
plain_global!(
    wl_compositor::WlCompositor,
    wp_viewporter::WpViewporter,
    fraction_manager::WpFractionalScaleManagerV1,
    layer_shell::ZwlrLayerShellV1,
);

impl GlobalDispatch<wl_shm::WlShm, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_shm::WlShm>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        let shm = init.init(resource, ());
        shm.format(wl_shm::Format::Argb8888);
        shm.format(wl_shm::Format::Xrgb8888);
    }
}

impl GlobalDispatch<wl_seat::WlSeat, ()> for Server {
    fn bind(
        _: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_seat::WlSeat>,
        (): &(),
        init: &mut DataInit<'_, Self>,
    ) {
        init.init(resource, ())
            .capabilities(wl_seat::Capability::all());
    }
}

impl GlobalDispatch<wl_output::WlOutput, OutputSpec> for Server {
    fn bind(
        state: &mut Self,
        _: &DisplayHandle,
        _: &Client,
        resource: New<wl_output::WlOutput>,
        spec: &OutputSpec,
        init: &mut DataInit<'_, Self>,
    ) {
        let (name, (x, y), (width, height), scale, transform) = *spec;
        let output = init.init(resource, name.to_string());
        output.geometry(
            x,
            y,
            600,
            340,
            wl_output::Subpixel::Unknown,
            "Test".into(),
            "Panel".into(),
            transform,
        );
        output.mode(wl_output::Mode::Current, width, height, 60_000);
        output.scale(scale);
        output.name(name.into());
        output.done();
        if let Some(known) = state.outputs.iter_mut().find(|o| o.0 .0 == name) {
            known.2.push(output);
        }
    }
}

impl Dispatch<wl_compositor::WlCompositor, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_compositor::WlCompositor,
        request: wl_compositor::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_compositor::Request::CreateSurface { id } => {
                init.init(id, ());
            }
            wl_compositor::Request::CreateRegion { id } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
}

impl Dispatch<layer_shell::ZwlrLayerShellV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &layer_shell::ZwlrLayerShellV1,
        request: layer_shell::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let layer_shell::Request::GetLayerSurface {
            id,
            surface,
            output,
            layer,
            ..
        } = request
        {
            assert!(state.role.is_none(), "the old surface is still up");
            state.role = Some(Role {
                surface,
                layer: init.init(id, ()),
                output: output
                    .and_then(|o| o.data::<String>().cloned())
                    .unwrap_or_default(),
                layer_kind: layer.into_result().unwrap(),
                anchor: 0,
                zone: 0,
                keyboard: None,
                acked: None,
            });
        }
    }
}

impl Dispatch<layer_surface::ZwlrLayerSurfaceV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &layer_surface::ZwlrLayerSurfaceV1,
        request: layer_surface::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        use layer_surface::Request;
        if matches!(request, Request::Destroy) {
            state.role = None;
            return;
        }
        let role = state.role.as_mut().unwrap();
        match request {
            Request::SetAnchor { anchor } => role.anchor = anchor.into_result().unwrap().bits(),
            Request::SetExclusiveZone { zone } => role.zone = zone,
            Request::SetKeyboardInteractivity {
                keyboard_interactivity,
            } => role.keyboard = Some(keyboard_interactivity.into_result().unwrap()),
            Request::AckConfigure { serial } => role.acked = Some(serial),
            _ => {}
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        surface: &wl_surface::WlSurface,
        request: wl_surface::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let ours = state.role.as_ref().is_some_and(|r| r.surface == *surface);
        match request {
            wl_surface::Request::Frame { callback } => {
                state.callbacks.push(init.init(callback, ()));
            }
            wl_surface::Request::SetBufferScale { scale } => state.buffer_scale = scale,
            wl_surface::Request::Attach { buffer, .. } if ours => state.attached = buffer,
            wl_surface::Request::Commit if ours => {
                state.commits += 1;
                if let Some(buffer) = state.attached.take() {
                    assert!(
                        state.role().acked.is_some(),
                        "drew before the first configure was acknowledged"
                    );
                    state.frame = buffer.data::<Pixels>().map(Pixels::read);
                    state.frames += 1;
                    buffer.release();
                }
            }
            wl_surface::Request::Destroy => {
                assert!(!ours, "destroyed before its layer surface");
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wl_seat::WlSeat,
        request: wl_seat::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            wl_seat::Request::GetTouch { id } => state.touch = Some(init.init(id, ())),
            wl_seat::Request::GetPointer { id } => state.pointer = Some(init.init(id, ())),
            wl_seat::Request::GetKeyboard { .. } => state.keyboard_asked_for = true,
            _ => {}
        }
    }
}

impl Dispatch<wp_viewporter::WpViewporter, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wp_viewporter::WpViewporter,
        request: wp_viewporter::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewporter::Request::GetViewport { id, .. } = request {
            init.init(id, ());
        }
    }
}

impl Dispatch<wp_viewport::WpViewport, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &wp_viewport::WpViewport,
        request: wp_viewport::Request,
        (): &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        if let wp_viewport::Request::SetDestination { width, height } = request {
            state.destination = (width > 0).then_some((width, height));
        }
    }
}

impl Dispatch<fraction_manager::WpFractionalScaleManagerV1, ()> for Server {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &fraction_manager::WpFractionalScaleManagerV1,
        request: fraction_manager::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let fraction_manager::Request::GetFractionalScale { id, .. } = request {
            state.fraction = Some(init.init(id, ()));
        }
    }
}

/// Where a buffer's pixels are.
struct Pixels {
    file: Arc<File>,
    offset: u64,
    size: (i32, i32),
    stride: usize,
}

impl Pixels {
    fn read(&self) -> Frame {
        let row = self.size.0 as usize * 4;
        let mut pixels = vec![0; row * self.size.1 as usize];
        for (y, line) in pixels.chunks_exact_mut(row).enumerate() {
            let at = self.offset + (y * self.stride) as u64;
            self.file.read_exact_at(line, at).unwrap();
        }
        Frame {
            size: self.size,
            pixels,
        }
    }
}

impl Dispatch<wl_shm::WlShm, ()> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_shm::WlShm,
        request: wl_shm::Request,
        (): &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm::Request::CreatePool { id, fd, .. } = request {
            init.init(id, Arc::new(File::from(fd)));
        }
    }
}

impl Dispatch<wl_shm_pool::WlShmPool, Arc<File>> for Server {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &wl_shm_pool::WlShmPool,
        request: wl_shm_pool::Request,
        file: &Arc<File>,
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let wl_shm_pool::Request::CreateBuffer {
            id,
            offset,
            width,
            height,
            stride,
            ..
        } = request
        {
            init.init(
                id,
                Pixels {
                    file: file.clone(),
                    offset: offset as u64,
                    size: (width, height),
                    stride: stride as usize,
                },
            );
        }
    }
}

/// Objects whose requests don't matter, with the data they carry.
macro_rules! ignore_requests {
    ($($interface:ty => $data:ty),* $(,)?) => {$(
        impl Dispatch<$interface, $data> for Server {
            fn request(
                _: &mut Self,
                _: &Client,
                _: &$interface,
                _: <$interface as Resource>::Request,
                _: &$data,
                _: &DisplayHandle,
                _: &mut DataInit<'_, Self>,
            ) {
            }
        }
    )*};
}
ignore_requests!(
    wl_buffer::WlBuffer => Pixels,
    wl_output::WlOutput => String,
    wl_region::WlRegion => (),
    wl_callback::WlCallback => (),
    wl_touch::WlTouch => (),
    wl_pointer::WlPointer => (),
    fraction::WpFractionalScaleV1 => (),
);
