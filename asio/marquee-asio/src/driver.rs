//! Game-facing ASIO COM object, stereo buffers, gain and optional WASAPI mirror.
//! The vendor hardware driver lives in the separate audio owner (`broker.rs`).
//! Hardware timing drives callbacks through shared memory; init failures are
//! reported to the game rather than starting a silent replacement clock.

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use marquee_asio_shared::{
    config_path, driver_log_path, status_path, volume::percent_to_gain, AsioConfig, AsioStatus,
    VolumeShare, CLSID_DATA1, CLSID_DATA2, CLSID_DATA3, CLSID_DATA4, DRIVER_NAME,
};
use windows_sys::core::GUID;

use crate::abi::*;
use crate::logging::{Level, Logger};

// HRESULTs used by the COM plumbing.
pub const S_OK: i32 = 0;
pub const S_FALSE: i32 = 1;
pub const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
pub const E_UNEXPECTED: i32 = 0x8000_FFFFu32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;

/// Frozen COM identity of the driver, built from the shared constants.
pub const DRIVER_CLSID: GUID = GUID {
    data1: CLSID_DATA1,
    data2: CLSID_DATA2,
    data3: CLSID_DATA3,
    data4: CLSID_DATA4,
};

/// `IID_IUnknown` — `{00000000-0000-0000-C000-000000000046}`.
pub const IID_IUNKNOWN: GUID = GUID {
    data1: 0,
    data2: 0,
    data3: 0,
    data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
};

pub fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

/// Live `AsioObject` count, so `DllCanUnloadNow` only unloads when idle.
static OBJECT_COUNT: AtomicU32 = AtomicU32::new(0);
static CLIENT_CLAIMED: AtomicBool = AtomicBool::new(false);

pub fn live_objects() -> u32 {
    OBJECT_COUNT.load(Ordering::Acquire)
}

/// Catch a panic at a C-ABI boundary and turn it into `on_panic` instead of
/// letting it cross into the game process. `profile.driver` builds with
/// `panic = "unwind"` precisely so this can work.
fn guard<T>(f: impl FnOnce() -> T, on_panic: T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(v) => v,
        Err(_) => on_panic,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Loaded,
    Initialized,
    Prepared,
    Starting,
    Running,
    Stopping,
}

/// Mutable driver state guarded by the object's mutex.
struct Inner {
    phase: Phase,
    sample_rate: f64,
    buffer_size: Long,
    callbacks: Option<AsioCallbacks>,
    /// ASIO route: the `ASIOCallbacks` struct handed to the downstream driver.
    /// It MUST outlive the stream — real drivers (e.g. Focusrite USB ASIO) retain
    /// the pointer and read it from their realtime thread, so a stack local would
    /// dangle and the driver would call a garbage/null slot (crash). Boxed so the
    /// address is stable while `Inner` moves.
    down_cbs: Option<Box<AsioCallbacks>>,
    /// The hardware driver, reached through the audio host. `Some` from a
    /// successful `init` until release; `init` fails rather than running
    /// without one. Behind an `Arc` so control methods can clone it out and call the
    /// downstream *without* holding the `Inner` mutex (a downstream call that
    /// re-enters our realtime `get_sample_position` must not contend the lock).
    downstream: Option<Arc<crate::asio_out::DownstreamDriver>>,
    /// Keeps the loopback tap alive while an ASIO-route stream runs.
    router: Option<Box<crate::asio_out::Router>>,
    loopback: Option<crate::loopback::LoopbackHandle>,
    last_error: String,
    log: Arc<Logger>,
    config: AsioConfig,
}

impl Inner {
    fn new() -> Inner {
        Inner {
            phase: Phase::Loaded,
            sample_rate: 48000.0,
            buffer_size: 256,
            callbacks: None,
            down_cbs: None,
            downstream: None,
            router: None,
            loopback: None,
            last_error: String::new(),
            log: Arc::new(Logger::default()),
            config: AsioConfig::default(),
        }
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What the running stream negotiated, reported back for the settings
/// "last session" line.
struct StreamInfo {
    mode: String,
    sample_rate: u32,
    buffer_frames: u32,
    latency_ms: f32,
    device_name: String,
}

/// Persist the driver → launcher status for the settings "last session" line.
fn write_status(info: &StreamInfo, mirror_active: bool, error: Option<String>) {
    let status = AsioStatus {
        mode: info.mode.clone(),
        sample_rate: info.sample_rate,
        buffer_frames: info.buffer_frames,
        latency_ms: info.latency_ms,
        output_device_name: info.device_name.clone(),
        mirror_active,
        error,
        written_unix: now_unix(),
    };
    let _ = marquee_asio_shared::atomic_write_json(&status_path(), &status);
}

fn write_status_error(msg: &str) {
    let status = AsioStatus {
        mode: "error".into(),
        error: Some(msg.to_string()),
        written_unix: now_unix(),
        ..Default::default()
    };
    let _ = marquee_asio_shared::atomic_write_json(&status_path(), &status);
}

/// The object handed to the host. `#[repr(C)]` with the vtable pointer first so
/// the memory layout matches what an ASIO host expects of a C++ COM object.
#[repr(C)]
pub struct AsioObject {
    vtable: *const IAsioVtbl,
    rc: AtomicU32,
    claimed: AtomicBool,
    inner: Mutex<Inner>,
    /// The downstream's `getSamplePosition` target, cached lock-free: the game
    /// polls it inside every `bufferSwitch`, where taking `Inner` could deadlock
    /// against a control thread mid-stop. The broker's position object lives as
    /// long as the downstream, so this is set at `init` and only cleared on
    /// release — a poll while stopped reads the last position, not zero.
    position_obj: AtomicPtr<c_void>,
}

impl AsioObject {
    /// Allocate a new object (ref count 1) and return a raw pointer the caller
    /// owns. Freed by `release` when the count hits zero.
    pub fn new_raw() -> *mut AsioObject {
        OBJECT_COUNT.fetch_add(1, Ordering::AcqRel);
        let obj = Box::new(AsioObject {
            vtable: &ASIO_VTBL,
            rc: AtomicU32::new(1),
            claimed: AtomicBool::new(false),
            inner: Mutex::new(Inner::new()),
            position_obj: AtomicPtr::new(std::ptr::null_mut()),
        });
        Box::into_raw(obj)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ---- IUnknown ----

    pub(crate) unsafe fn qi(
        this: *mut AsioObject,
        riid: *const GUID,
        ppv: *mut *mut c_void,
    ) -> i32 {
        if riid.is_null() || ppv.is_null() {
            return E_INVALIDARG;
        }
        let iid = &*riid;
        // The ASIO wart: hosts QueryInterface for the driver's *own CLSID* as
        // the interface id, as well as for IUnknown.
        if guid_eq(iid, &DRIVER_CLSID) || guid_eq(iid, &IID_IUNKNOWN) {
            AsioObject::add_ref(this);
            *ppv = this as *mut c_void;
            S_OK
        } else {
            *ppv = core::ptr::null_mut();
            E_NOINTERFACE
        }
    }

    unsafe fn add_ref(this: *mut AsioObject) -> u32 {
        (*this).rc.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub(crate) unsafe fn release(this: *mut AsioObject) -> u32 {
        let prev = (*this).rc.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            // Last reference: reconstruct and drop the box (Drop stops the clock).
            drop(Box::from_raw(this));
            0
        } else {
            prev - 1
        }
    }

    // ---- IASIO ----

    unsafe fn init(&self, _sys: *mut c_void) -> AsioBool {
        {
            let mut inner = self.lock();
            if inner.phase != Phase::Loaded {
                return ASIO_TRUE; // idempotent re-init
            }
            // Claimed but still Loaded: another thread's init on this object is
            // loading the downstream right now (the lock isn't held for that).
            if self.claimed.load(Ordering::Acquire) {
                inner.last_error = "init is already in progress".into();
                return ASIO_FALSE;
            }
            if CLIENT_CLAIMED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                inner.last_error =
                    "another Marquee ASIO client is initialized in this process".into();
                return ASIO_FALSE;
            }
            self.claimed.store(true, Ordering::Release);
        }

        // Everything from here to the publish below runs without the Inner
        // lock: loading the downstream spawns the audio host and waits up to
        // ten seconds for its pipe, and nothing else on this object should
        // stall behind that. The claim above keeps a second init out.
        let config = load_config();
        let log = Arc::new(Logger::open(
            driver_log_path(),
            Level::parse(&config.log_level),
        ));
        // The client name is optional (only a launcher that knows what it
        // started fills it in), so it's left out rather than logged as ''.
        let client = if config.game_name.is_empty() {
            String::new()
        } else {
            format!(" client='{}'", config.game_name)
        };
        log.info(&format!(
            "init: {DRIVER_NAME}{client} (downstream='{}', buffer_frames={})",
            config.output_asio_driver, config.buffer_frames
        ));
        // Without the hardware driver there is no audio path, so fail init
        // visibly (the host app reports it) and record why in the log/status file.
        let loaded = crate::asio_out::load(&config.output_asio_driver, &log);

        let mut inner = self.lock();
        match loaded {
            Ok(ds) => {
                self.position_obj.store(ds.obj_ptr(), Ordering::Release);
                inner.downstream = Some(Arc::new(ds));
            }
            Err(e) => {
                log.error(&format!("downstream ASIO unavailable ({e})"));
                write_status_error(&e);
                inner.last_error = e;
                inner.log = log;
                self.claimed.store(false, Ordering::Release);
                CLIENT_CLAIMED.store(false, Ordering::Release);
                return ASIO_FALSE;
            }
        }
        inner.sample_rate = 48000.0;
        inner.buffer_size = if config.buffer_frames > 0 {
            config.buffer_frames as Long
        } else {
            256
        };
        inner.config = config;
        inner.log = log;
        inner.phase = Phase::Initialized;
        ASIO_TRUE
    }

    unsafe fn get_driver_name(&self, name: *mut u8) {
        if name.is_null() {
            return;
        }
        // ASIO driver-name buffers are conventionally 32 bytes.
        let dst = std::slice::from_raw_parts_mut(name, 32);
        write_cstr(dst, DRIVER_NAME);
    }

    fn get_driver_version(&self) -> Long {
        1
    }

    unsafe fn get_error_message(&self, string: *mut u8) {
        if string.is_null() {
            return;
        }
        let inner = self.lock();
        let dst = std::slice::from_raw_parts_mut(string, 124);
        write_cstr(dst, &inner.last_error);
    }

    /// The hardware driver, or `ASE_NotPresent` before a successful `init`.
    fn downstream(&self) -> Result<Arc<crate::asio_out::DownstreamDriver>, AsioError> {
        self.lock().downstream.clone().ok_or(ASE_NotPresent)
    }

    fn start(&self) -> AsioError {
        // Clone the downstream Arc out and release the lock BEFORE calling into
        // it: the callback thread may re-enter control methods, and holding
        // `Inner` across the call would let a concurrent stop deadlock.
        let ds = {
            let mut inner = self.lock();
            if inner.phase != Phase::Prepared {
                return ASE_InvalidMode;
            }
            let Some(ds) = inner.downstream.clone() else {
                return ASE_NotPresent;
            };
            inner.phase = Phase::Starting;
            ds
        };
        // SAFETY: `ds` is a live downstream (we hold an Arc); no pointer arguments.
        let r = unsafe { ds.start() };
        if r != ASE_OK {
            let mut inner = self.lock();
            inner.phase = Phase::Prepared;
            inner.last_error = format!("downstream start failed: {r}");
            return r;
        }
        let (mut il, mut ol) = (0, 0);
        // SAFETY: live downstream; the out-pointers are locals.
        unsafe { ds.get_latencies(&mut il, &mut ol) };
        // Report the downstream's *actual* rate: the host may never have
        // called setSampleRate, leaving our cached value at its default.
        let mut rate: AsioSampleRate = 0.0;
        // SAFETY: live downstream; the out-pointer is a local.
        if unsafe { ds.get_sample_rate(&mut rate) } == ASE_OK && rate > 0.0 {
            self.lock().sample_rate = rate;
        }
        let name = ds.name().to_string();
        let mut inner = self.lock();
        let latency_ms = ol as f32 / inner.sample_rate.max(1.0) as f32 * 1000.0;
        let mirror = inner.loopback.is_some();
        let info = StreamInfo {
            mode: "asio".into(),
            sample_rate: inner.sample_rate as u32,
            buffer_frames: inner.buffer_size as u32,
            latency_ms,
            device_name: name.clone(),
        };
        inner.log.info(&format!(
            "start: ASIO route -> '{name}' / {} Hz / {} frames / ~{latency_ms:.1} ms, loopback={mirror}",
            inner.sample_rate, inner.buffer_size
        ));
        inner.phase = Phase::Running;
        write_status(&info, mirror, None);
        ASE_OK
    }

    fn stop(&self) -> AsioError {
        // Act after releasing the lock: the callback thread may re-enter
        // methods, so holding it across the stop would deadlock. The loopback
        // and tap stay up between stop/start cycles.
        let ds = {
            let mut inner = self.lock();
            match inner.phase {
                Phase::Prepared | Phase::Initialized | Phase::Loaded => return ASE_OK,
                Phase::Starting | Phase::Stopping => return ASE_InvalidMode,
                Phase::Running => {
                    inner.phase = Phase::Stopping;
                    inner.downstream.clone()
                }
            }
        };
        let Some(ds) = ds else {
            return ASE_NotPresent;
        };
        // SAFETY: live downstream (we hold an Arc); no pointer arguments.
        let r = unsafe { ds.stop() }; // blocks until the callback thread quiesces
        let mut inner = self.lock();
        inner.log.info(&format!("stop: {r}"));
        if r != ASE_OK {
            inner.phase = Phase::Running;
            inner.last_error = format!("downstream stop failed: {r}");
            return r;
        }
        inner.phase = Phase::Prepared;
        ASE_OK
    }

    unsafe fn get_channels(&self, num_in: *mut Long, num_out: *mut Long) -> AsioError {
        if num_in.is_null() || num_out.is_null() {
            return ASE_InvalidParameter;
        }
        match self.downstream() {
            Ok(ds) => ds.get_channels(num_in, num_out),
            Err(e) => e,
        }
    }

    unsafe fn get_latencies(&self, input: *mut Long, output: *mut Long) -> AsioError {
        if input.is_null() || output.is_null() {
            return ASE_InvalidParameter;
        }
        match self.downstream() {
            Ok(ds) => ds.get_latencies(input, output),
            Err(e) => e,
        }
    }

    unsafe fn get_buffer_size(
        &self,
        min: *mut Long,
        max: *mut Long,
        preferred: *mut Long,
        granularity: *mut Long,
    ) -> AsioError {
        if min.is_null() || max.is_null() || preferred.is_null() || granularity.is_null() {
            return ASE_InvalidParameter;
        }
        let (ds, override_frames) = {
            let inner = self.lock();
            let Some(ds) = inner.downstream.clone() else {
                return ASE_NotPresent;
            };
            (ds, inner.config.buffer_frames)
        };
        // Report the downstream's real limits, but let the user override the
        // *preferred* size (the host adopts it verbatim — confirmed by reversing
        // bm2dx). Clamped to what the downstream actually supports, so an
        // out-of-range choice can't break it.
        let rc = ds.get_buffer_size(min, max, preferred, granularity);
        if rc == ASE_OK && override_frames > 0 {
            *preferred = align_buffer_size(override_frames as Long, *min, *max, *granularity);
        }
        rc
    }

    fn can_sample_rate(&self, rate: AsioSampleRate) -> AsioError {
        match self.downstream() {
            // SAFETY: live downstream; no pointer arguments.
            Ok(ds) => unsafe { ds.can_sample_rate(rate) },
            Err(e) => e,
        }
    }

    unsafe fn get_sample_rate(&self, rate: *mut AsioSampleRate) -> AsioError {
        if rate.is_null() {
            return ASE_InvalidParameter;
        }
        match self.downstream() {
            Ok(ds) => ds.get_sample_rate(rate),
            Err(e) => e,
        }
    }

    fn set_sample_rate(&self, rate: AsioSampleRate) -> AsioError {
        let ds = match self.downstream() {
            Ok(ds) => ds,
            Err(e) => return e,
        };
        // SAFETY: live downstream; no pointer arguments.
        let r = unsafe { ds.set_sample_rate(rate) };
        if r == ASE_OK {
            self.lock().sample_rate = rate;
        }
        r
    }

    unsafe fn get_clock_sources(&self, clocks: *mut AsioClockSource, num: *mut Long) -> AsioError {
        if clocks.is_null() || num.is_null() || *num < 1 {
            return ASE_InvalidParameter;
        }
        let c = &mut *clocks;
        c.index = 0;
        c.associatedChannel = -1;
        c.associatedGroup = -1;
        c.isCurrentSource = ASIO_TRUE;
        write_cstr(&mut c.name, "Internal");
        *num = 1;
        ASE_OK
    }

    fn set_clock_source(&self, reference: Long) -> AsioError {
        if reference == 0 {
            ASE_OK
        } else {
            ASE_NotPresent
        }
    }

    unsafe fn get_sample_position(
        &self,
        spos: *mut AsioSamples,
        tstamp: *mut AsioTimeStamp,
    ) -> AsioError {
        if spos.is_null() || tstamp.is_null() {
            return ASE_InvalidParameter;
        }
        // Lock-free on purpose — see `position_obj`.
        let obj = self.position_obj.load(Ordering::Acquire);
        if obj.is_null() {
            return ASE_NotPresent;
        }
        crate::asio_out::call_get_sample_position(obj, spos, tstamp)
    }

    unsafe fn get_channel_info(&self, info: *mut AsioChannelInfo) -> AsioError {
        if info.is_null() {
            return ASE_InvalidParameter;
        }
        match self.downstream() {
            Ok(ds) => ds.get_channel_info(info),
            Err(e) => e,
        }
    }

    unsafe fn create_buffers(
        &self,
        infos: *mut AsioBufferInfo,
        num_channels: Long,
        buffer_size: Long,
        callbacks: *mut AsioCallbacks,
    ) -> AsioError {
        let mut inner = self.lock();
        if inner.phase != Phase::Initialized {
            return ASE_InvalidMode;
        }
        if infos.is_null()
            || callbacks.is_null()
            || !(1..=2).contains(&num_channels)
            || buffer_size <= 0
        {
            return ASE_InvalidParameter;
        }
        let cbs = *callbacks;
        if cbs.bufferSwitch.is_none() {
            inner.last_error = "host provided no bufferSwitch callback".into();
            return ASE_InvalidParameter;
        }
        self.create_buffers_asio(&mut inner, infos, num_channels, buffer_size, cbs)
    }

    /// `createBuffers` through the audio host: the game writes into buffers the
    /// broker hands back, and the proxy callbacks run the volume/loopback tap
    /// on them before the owner converts them for the hardware.
    unsafe fn create_buffers_asio(
        &self,
        inner: &mut Inner,
        infos: *mut AsioBufferInfo,
        num_channels: Long,
        buffer_size: Long,
        game_cbs: AsioCallbacks,
    ) -> AsioError {
        let Some(ds) = inner.downstream.clone() else {
            return ASE_NotPresent;
        };
        let infos_slice = std::slice::from_raw_parts_mut(infos, num_channels as usize);
        // Our own array to receive the downstream's buffer pointers.
        let mut down_infos: Vec<AsioBufferInfo> = infos_slice
            .iter()
            .map(|bi| AsioBufferInfo {
                isInput: bi.isInput,
                channelNum: bi.channelNum,
                buffers: [core::ptr::null_mut(); 2],
            })
            .collect();

        let loopback_on = inner.config.mirror_enabled && !inner.config.mirror_device_id.is_empty();
        let mirror_dev = inner.config.mirror_device_id.clone();
        let log = inner.log.clone();

        // Always hand the downstream our proxy trampolines. The tap is needed
        // for the loopback copy *and* for the output volume pass, and volume can
        // change mid-session, so it can't be decided from config here.
        let down_cbs = crate::asio_out::proxy_callbacks_for_tap(game_cbs);
        // Give the callbacks a stable heap address that outlives this call — the
        // downstream retains this pointer and reads it from its realtime thread.
        // A stack local here dangles once we return and the driver then calls a
        // garbage/null callback slot (observed: Focusrite crashes ~seconds in with
        // "execute at 0x0"). Boxed in Inner, freed only at disposeBuffers.
        let down_cbs_ptr: *mut AsioCallbacks = &mut **inner.down_cbs.insert(Box::new(down_cbs));

        let (rc, channels, sample_type) = {
            let rc = ds.create_buffers(
                down_infos.as_mut_ptr(),
                num_channels,
                buffer_size,
                down_cbs_ptr,
            );
            if rc != ASE_OK {
                (rc, Vec::new(), ASIOSTInt32LSB)
            } else {
                // The tap reads and writes these buffers directly, so it needs
                // the downstream's real sample format.
                let mut st = ASIOSTInt32LSB;
                let mut ci = AsioChannelInfo {
                    channel: down_infos.first().map(|d| d.channelNum).unwrap_or(0),
                    isInput: ASIO_FALSE,
                    isActive: 0,
                    channelGroup: 0,
                    sample_type: ASIOSTInt32LSB,
                    name: [0u8; 32],
                };
                if ds.get_channel_info(&mut ci) == ASE_OK {
                    st = ci.sample_type;
                }
                // Outputs only: input buffers carry the hardware's data, which is
                // neither ours to scale nor meaningful to mirror.
                let channels: Vec<[*mut c_void; 2]> = down_infos
                    .iter()
                    .filter(|d| d.isInput == ASIO_FALSE)
                    .map(|d| d.buffers)
                    .collect();
                (rc, channels, st)
            }
        };
        if rc != ASE_OK {
            inner.last_error = format!("downstream create_buffers failed: {rc}");
            return rc;
        }

        // The game writes into the buffers the downstream handed back.
        for (g, d) in infos_slice.iter_mut().zip(down_infos.iter()) {
            g.buffers = d.buffers;
        }
        inner.buffer_size = buffer_size;
        inner.callbacks = Some(game_cbs);

        let mut ring = None;
        if loopback_on {
            let mut rate = 0.0;
            if ds.get_sample_rate(&mut rate) == ASE_OK && rate > 0.0 {
                inner.sample_rate = rate;
            }
            match crate::loopback::start_loopback(mirror_dev, inner.sample_rate as u32, log) {
                Ok((lb, r)) => {
                    ring = Some(r);
                    inner.loopback = Some(lb);
                }
                Err(e) => inner.log.error(&format!("loopback disabled: {e}")),
            }
        }
        // Live volume from the launcher; if the shared block isn't reachable the
        // router falls back to the levels in asio.json (fixed for the session).
        let volume = VolumeShare::create_or_open().map(|(v, created)| {
            if created {
                v.set_output_gain(percent_to_gain(inner.config.output_volume));
                v.set_loopback_gain(percent_to_gain(inner.config.loopback_volume));
            }
            v
        });
        if volume.is_none() {
            inner
                .log
                .info("live volume unavailable; using the levels from asio.json");
        }
        inner.router = Some(crate::asio_out::publish_router(
            game_cbs,
            channels,
            sample_type,
            buffer_size as usize,
            ring,
            volume,
            percent_to_gain(inner.config.output_volume),
            percent_to_gain(inner.config.loopback_volume),
        ));
        // Log whether the host offers bufferSwitchTimeInfo: if it does, the
        // downstream will use it in preference to bufferSwitch, so the tap has to
        // wrap that slot (and must never null it out).
        inner.log.info(&format!(
            "ASIO route createBuffers: {num_channels} ch / {buffer_size} frames \
             (loopback={loopback_on}, host time_info={}, volume {}%/{}%)",
            game_cbs.bufferSwitchTimeInfo.is_some(),
            inner.config.output_volume,
            inner.config.loopback_volume
        ));
        inner.phase = Phase::Prepared;
        ASE_OK
    }

    fn dispose_buffers(&self) -> AsioError {
        let ds = self.lock().downstream.clone();
        if let Some(ds) = ds {
            let r = self.stop();
            if r != ASE_OK {
                return r;
            }
            // SAFETY: live downstream, and stopped just above, so no callback
            // is still reading the buffers being freed.
            let r = unsafe { ds.dispose_buffers() };
            let mut inner = self.lock();
            inner.log.info(&format!("disposeBuffers: {r}"));
            if r != ASE_OK {
                inner.last_error = format!("downstream dispose failed: {r}");
                return r; // retain callbacks/buffers so cleanup can be retried
            }
            crate::asio_out::clear_tap();
            inner.router.take();
            inner.down_cbs.take();
            let loopback = inner.loopback.take();
            inner.callbacks = None;
            inner.phase = Phase::Initialized;
            drop(inner);
            drop(loopback);
            return ASE_OK;
        }
        ASE_InvalidMode
    }

    fn control_panel(&self) -> AsioError {
        // Before init there is no hardware panel to open; point at the apps.
        match self.downstream() {
            // SAFETY: live downstream; no pointer arguments.
            Ok(ds) => unsafe { ds.control_panel() },
            Err(_) => {
                show_control_panel();
                ASE_OK
            }
        }
    }

    fn future(&self, _selector: Long, _opt: *mut c_void) -> AsioError {
        // No extended features implemented; the SDK treats this as "unsupported".
        ASE_NotPresent
    }

    fn output_ready(&self) -> AsioError {
        // The broker publishes output after the complete game callback, including
        // our gain/mirror pass. This method is callback-safe and never locks.
        ASE_NotPresent
    }
}

impl Drop for AsioObject {
    fn drop(&mut self) {
        let _ = self.dispose_buffers();
        // Retire the position pointer before the object backing it goes away.
        self.position_obj
            .store(std::ptr::null_mut(), Ordering::Release);
        // Take and release the downstream while every pointer it retained is
        // still backed by Inner, even if explicit disposal returned an error.
        let ds = self.lock().downstream.take();
        drop(ds);
        if self.claimed.swap(false, Ordering::AcqRel) {
            crate::asio_out::clear_tap();
            CLIENT_CLAIMED.store(false, Ordering::Release);
        }
        self.lock().log.info("release: audio client closed");
        OBJECT_COUNT.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Fit a requested buffer size to what a driver actually accepts: clamp to
/// `[min, max]` and honour its `granularity` convention — `-1` means powers of
/// two, `0` means the size is fixed (caller's request is ignored), and `> 0`
/// means multiples of that value.
pub(crate) fn align_buffer_size(requested: Long, min: Long, max: Long, granularity: Long) -> Long {
    if min <= 0 || max < min {
        return requested.max(1);
    }
    if granularity == 0 {
        return min; // fixed size — min == max == the only legal value
    }
    let v = requested.clamp(min, max);
    let aligned = if granularity < 0 {
        // Largest power of two <= v.
        1 << (31 - (v as u32).leading_zeros())
    } else {
        // Largest multiple of `granularity` (offset from min) that is <= v.
        min + ((v - min) / granularity) * granularity
    };
    aligned.clamp(min, max)
}

pub(crate) fn load_config() -> AsioConfig {
    std::fs::read_to_string(config_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(windows)]
fn show_control_panel() {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONINFORMATION, MB_OK};
    // Shown by the *game*, inside the game's process, when the user opens the
    // driver's control panel. It must not name a particular app: whichever one
    // installed the driver may not be the one the user has.
    let text: Vec<u16> =
        "Configure Marquee ASIO from its tray icon, or from the app that installed it.\0"
            .encode_utf16()
            .collect();
    let caption: Vec<u16> = "Marquee ASIO\0".encode_utf16().collect();
    // SAFETY: both strings are NUL-terminated locals that outlive the call.
    unsafe {
        MessageBoxW(
            core::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK | MB_ICONINFORMATION,
        );
    }
}

#[cfg(not(windows))]
fn show_control_panel() {}

// The `IASIO` vtable and its extern thunks, stamped once per arch with the
// correct calling convention (thiscall on x86, system on x64). See abi.rs for
// why the convention differs.
macro_rules! define_asio_vtable {
    ($com:literal, $abi:literal) => {
        #[repr(C)]
        pub struct IAsioVtbl {
            pub query_interface:
                unsafe extern $com fn(*mut AsioObject, *const GUID, *mut *mut c_void) -> i32,
            pub add_ref: unsafe extern $com fn(*mut AsioObject) -> u32,
            pub release: unsafe extern $com fn(*mut AsioObject) -> u32,
            pub init: unsafe extern $abi fn(*mut AsioObject, *mut c_void) -> AsioBool,
            pub get_driver_name: unsafe extern $abi fn(*mut AsioObject, *mut u8),
            pub get_driver_version: unsafe extern $abi fn(*mut AsioObject) -> Long,
            pub get_error_message: unsafe extern $abi fn(*mut AsioObject, *mut u8),
            pub start: unsafe extern $abi fn(*mut AsioObject) -> AsioError,
            pub stop: unsafe extern $abi fn(*mut AsioObject) -> AsioError,
            pub get_channels:
                unsafe extern $abi fn(*mut AsioObject, *mut Long, *mut Long) -> AsioError,
            pub get_latencies:
                unsafe extern $abi fn(*mut AsioObject, *mut Long, *mut Long) -> AsioError,
            pub get_buffer_size: unsafe extern $abi fn(
                *mut AsioObject,
                *mut Long,
                *mut Long,
                *mut Long,
                *mut Long,
            ) -> AsioError,
            pub can_sample_rate:
                unsafe extern $abi fn(*mut AsioObject, AsioSampleRate) -> AsioError,
            pub get_sample_rate:
                unsafe extern $abi fn(*mut AsioObject, *mut AsioSampleRate) -> AsioError,
            pub set_sample_rate:
                unsafe extern $abi fn(*mut AsioObject, AsioSampleRate) -> AsioError,
            pub get_clock_sources: unsafe extern $abi fn(
                *mut AsioObject,
                *mut AsioClockSource,
                *mut Long,
            ) -> AsioError,
            pub set_clock_source: unsafe extern $abi fn(*mut AsioObject, Long) -> AsioError,
            pub get_sample_position: unsafe extern $abi fn(
                *mut AsioObject,
                *mut AsioSamples,
                *mut AsioTimeStamp,
            ) -> AsioError,
            pub get_channel_info:
                unsafe extern $abi fn(*mut AsioObject, *mut AsioChannelInfo) -> AsioError,
            pub create_buffers: unsafe extern $abi fn(
                *mut AsioObject,
                *mut AsioBufferInfo,
                Long,
                Long,
                *mut AsioCallbacks,
            ) -> AsioError,
            pub dispose_buffers: unsafe extern $abi fn(*mut AsioObject) -> AsioError,
            pub control_panel: unsafe extern $abi fn(*mut AsioObject) -> AsioError,
            pub future: unsafe extern $abi fn(*mut AsioObject, Long, *mut c_void) -> AsioError,
            pub output_ready: unsafe extern $abi fn(*mut AsioObject) -> AsioError,
        }

        unsafe extern $com fn t_query_interface(
            this: *mut AsioObject,
            riid: *const GUID,
            ppv: *mut *mut c_void,
        ) -> i32 {
            guard(|| AsioObject::qi(this, riid, ppv), E_UNEXPECTED)
        }
        unsafe extern $com fn t_add_ref(this: *mut AsioObject) -> u32 {
            guard(|| AsioObject::add_ref(this), 0)
        }
        unsafe extern $com fn t_release(this: *mut AsioObject) -> u32 {
            guard(|| AsioObject::release(this), 0)
        }
        unsafe extern $abi fn t_init(this: *mut AsioObject, sys: *mut c_void) -> AsioBool {
            guard(|| (*this).init(sys), ASIO_FALSE)
        }
        unsafe extern $abi fn t_get_driver_name(this: *mut AsioObject, name: *mut u8) {
            guard(|| (*this).get_driver_name(name), ())
        }
        unsafe extern $abi fn t_get_driver_version(this: *mut AsioObject) -> Long {
            guard(|| (*this).get_driver_version(), 0)
        }
        unsafe extern $abi fn t_get_error_message(this: *mut AsioObject, s: *mut u8) {
            guard(|| (*this).get_error_message(s), ())
        }
        unsafe extern $abi fn t_start(this: *mut AsioObject) -> AsioError {
            guard(|| (*this).start(), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_stop(this: *mut AsioObject) -> AsioError {
            guard(|| (*this).stop(), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_get_channels(
            this: *mut AsioObject,
            i: *mut Long,
            o: *mut Long,
        ) -> AsioError {
            guard(|| (*this).get_channels(i, o), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_get_latencies(
            this: *mut AsioObject,
            i: *mut Long,
            o: *mut Long,
        ) -> AsioError {
            guard(|| (*this).get_latencies(i, o), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_get_buffer_size(
            this: *mut AsioObject,
            mn: *mut Long,
            mx: *mut Long,
            pf: *mut Long,
            gr: *mut Long,
        ) -> AsioError {
            guard(|| (*this).get_buffer_size(mn, mx, pf, gr), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_can_sample_rate(
            this: *mut AsioObject,
            r: AsioSampleRate,
        ) -> AsioError {
            guard(|| (*this).can_sample_rate(r), ASE_NoClock)
        }
        unsafe extern $abi fn t_get_sample_rate(
            this: *mut AsioObject,
            r: *mut AsioSampleRate,
        ) -> AsioError {
            guard(|| (*this).get_sample_rate(r), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_set_sample_rate(
            this: *mut AsioObject,
            r: AsioSampleRate,
        ) -> AsioError {
            guard(|| (*this).set_sample_rate(r), ASE_NoClock)
        }
        unsafe extern $abi fn t_get_clock_sources(
            this: *mut AsioObject,
            c: *mut AsioClockSource,
            n: *mut Long,
        ) -> AsioError {
            guard(|| (*this).get_clock_sources(c, n), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_set_clock_source(this: *mut AsioObject, r: Long) -> AsioError {
            guard(|| (*this).set_clock_source(r), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_get_sample_position(
            this: *mut AsioObject,
            s: *mut AsioSamples,
            t: *mut AsioTimeStamp,
        ) -> AsioError {
            guard(|| (*this).get_sample_position(s, t), ASE_SPNotAdvancing)
        }
        unsafe extern $abi fn t_get_channel_info(
            this: *mut AsioObject,
            info: *mut AsioChannelInfo,
        ) -> AsioError {
            guard(|| (*this).get_channel_info(info), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_create_buffers(
            this: *mut AsioObject,
            infos: *mut AsioBufferInfo,
            nc: Long,
            bs: Long,
            cbs: *mut AsioCallbacks,
        ) -> AsioError {
            guard(|| (*this).create_buffers(infos, nc, bs, cbs), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_dispose_buffers(this: *mut AsioObject) -> AsioError {
            guard(|| (*this).dispose_buffers(), ASE_HWMalfunction)
        }
        unsafe extern $abi fn t_control_panel(this: *mut AsioObject) -> AsioError {
            guard(|| (*this).control_panel(), ASE_OK)
        }
        unsafe extern $abi fn t_future(
            this: *mut AsioObject,
            sel: Long,
            opt: *mut c_void,
        ) -> AsioError {
            guard(|| (*this).future(sel, opt), ASE_NotPresent)
        }
        unsafe extern $abi fn t_output_ready(this: *mut AsioObject) -> AsioError {
            guard(|| (*this).output_ready(), ASE_OK)
        }

        pub static ASIO_VTBL: IAsioVtbl = IAsioVtbl {
            query_interface: t_query_interface,
            add_ref: t_add_ref,
            release: t_release,
            init: t_init,
            get_driver_name: t_get_driver_name,
            get_driver_version: t_get_driver_version,
            get_error_message: t_get_error_message,
            start: t_start,
            stop: t_stop,
            get_channels: t_get_channels,
            get_latencies: t_get_latencies,
            get_buffer_size: t_get_buffer_size,
            can_sample_rate: t_can_sample_rate,
            get_sample_rate: t_get_sample_rate,
            set_sample_rate: t_set_sample_rate,
            get_clock_sources: t_get_clock_sources,
            set_clock_source: t_set_clock_source,
            get_sample_position: t_get_sample_position,
            get_channel_info: t_get_channel_info,
            create_buffers: t_create_buffers,
            dispose_buffers: t_dispose_buffers,
            control_panel: t_control_panel,
            future: t_future,
            output_ready: t_output_ready,
        };
    };
}

#[cfg(target_arch = "x86")]
define_asio_vtable!("stdcall", "thiscall");
#[cfg(not(target_arch = "x86"))]
define_asio_vtable!("system", "system");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iunknown_guid_is_canonical() {
        assert_eq!(IID_IUNKNOWN.data4, [0xC0, 0, 0, 0, 0, 0, 0, 0x46]);
    }

    #[test]
    fn driver_clsid_matches_shared_constants() {
        assert_eq!(DRIVER_CLSID.data1, CLSID_DATA1);
        assert_eq!(DRIVER_CLSID.data4, CLSID_DATA4);
    }

    #[test]
    fn guid_eq_detects_difference() {
        assert!(guid_eq(&DRIVER_CLSID, &DRIVER_CLSID));
        assert!(!guid_eq(&DRIVER_CLSID, &IID_IUNKNOWN));
    }

    #[test]
    fn align_buffer_size_honours_granularity() {
        // Powers of two (granularity -1).
        assert_eq!(align_buffer_size(256, 64, 2048, -1), 256);
        assert_eq!(align_buffer_size(1000, 64, 2048, -1), 512); // rounds down
        assert_eq!(align_buffer_size(1, 64, 2048, -1), 64); // clamped up
        assert_eq!(align_buffer_size(99999, 64, 2048, -1), 2048); // clamped down

        // Multiples of 16 — the Focusrite's advertised granularity.
        assert_eq!(align_buffer_size(256, 16, 1024, 16), 256);
        assert_eq!(align_buffer_size(250, 16, 1024, 16), 240);
        assert_eq!(align_buffer_size(4096, 16, 1024, 16), 1024); // clamped

        // Fixed-size drivers (granularity 0) ignore the request.
        assert_eq!(align_buffer_size(512, 128, 128, 0), 128);
    }

    /// Regression guard for the ASIO→ASIO crash: with a downstream active, the
    /// game polls `get_sample_position` on the downstream realtime thread inside
    /// every bufferSwitch. It must NOT take the `Inner` mutex — doing so deadlocks
    /// against a control thread mid-stop. We hold the lock on this thread and run
    /// the call on another: if it locked, it would block on our guard.
    #[cfg(not(target_arch = "x86"))]
    #[test]
    fn get_sample_position_lockfree_when_downstream_present() {
        let raw = AsioObject::new_raw();
        let obj: &AsioObject = unsafe { &*raw };
        obj.position_obj.store(
            crate::asio_out::test_support::fake_downstream_obj(),
            Ordering::Release,
        );

        let guard = obj.inner.lock().unwrap(); // hold Inner on this thread
        let raw_usize = raw as usize;
        let handle = std::thread::spawn(move || {
            let obj: &AsioObject = unsafe { &*(raw_usize as *const AsioObject) };
            let mut s = AsioSamples::default();
            let mut t = AsioTimeStamp::default();
            let rc = unsafe { obj.get_sample_position(&mut s, &mut t) };
            (rc, s.to_u64())
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(
            handle.is_finished(),
            "get_sample_position blocked on the Inner mutex with a downstream present"
        );
        let (rc, pos) = handle.join().unwrap();
        assert_eq!(rc, ASE_OK);
        assert_eq!(pos, crate::asio_out::test_support::FAKE_POS);

        drop(guard);
        // Not a real downstream: don't let Drop call through it.
        obj.position_obj
            .store(std::ptr::null_mut(), Ordering::Release);
        unsafe { AsioObject::release(raw) };
    }

    /// `init` drops the lock while it loads the downstream; a second init on
    /// the same object meanwhile must be turned away, not run a second load.
    #[test]
    fn init_while_another_init_loads_is_refused() {
        let raw = AsioObject::new_raw();
        // SAFETY: `raw` is a live object from new_raw, released at the end.
        let obj: &AsioObject = unsafe { &*raw };
        obj.claimed.store(true, Ordering::Release); // as the loading init leaves it
                                                    // SAFETY: init ignores its sys pointer.
        let rc = unsafe { obj.init(std::ptr::null_mut()) };
        assert_eq!(rc, ASIO_FALSE);
        assert_eq!(obj.lock().last_error, "init is already in progress");
        assert_eq!(obj.lock().phase, Phase::Loaded);
        // Not a real claim on CLIENT_CLAIMED: don't let Drop release that.
        obj.claimed.store(false, Ordering::Release);
        // SAFETY: the one reference new_raw handed out.
        unsafe { AsioObject::release(raw) };
    }

    #[test]
    fn vtable_has_24_slots() {
        // 3 IUnknown + 21 IASIO methods, each a pointer.
        assert_eq!(
            core::mem::size_of::<IAsioVtbl>(),
            24 * core::mem::size_of::<*const c_void>()
        );
    }
}
