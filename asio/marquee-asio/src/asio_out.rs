//! Downstream ASIO control and game-side gain/loopback processing.
//! `load` connects to the isolated audio owner. Only that owner calls `load_local`
//! to instantiate the vendor COM driver. Game buffers are stereo i32; the owner
//! converts them to the hardware format after the complete game-side callback.
//! Callback routing is single-instance per game process.

#![allow(non_snake_case)]

use core::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};
use std::sync::Arc;

use windows_sys::core::GUID;
use windows_sys::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    KEY_WOW64_64KEY, REG_SZ,
};

use marquee_asio_shared::{volume::UNITY_GAIN, VolumeShare};

use crate::abi::*;
use crate::logging::Logger;
use crate::ring::SpscRing;

/// The downstream driver's `IASIO`, called through its vtable. `this` is the
/// downstream object.
///
/// Two conventions on x86: `IASIO` is a C++ class deriving from `IUnknown`, so
/// its own virtuals are `__thiscall` (MSVC's default) but the inherited
/// `IUnknown` trio is `STDMETHODCALLTYPE` — `__stdcall`. Calling `release` as
/// thiscall passes `this` in ECX where the callee expects it on the stack, and
/// its `ret 4` then unbalances ours: a hard crash at teardown, which is exactly
/// what a 32-bit run against a real device did. x64 has one convention, so the
/// split only matters here.
macro_rules! define_caller {
    ($com:literal, $abi:literal) => {
        #[repr(C)]
        struct IAsioCall {
            query_interface:
                unsafe extern $com fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
            add_ref: unsafe extern $com fn(*mut c_void) -> u32,
            release: unsafe extern $com fn(*mut c_void) -> u32,
            init: unsafe extern $abi fn(*mut c_void, *mut c_void) -> AsioBool,
            get_driver_name: unsafe extern $abi fn(*mut c_void, *mut u8),
            get_driver_version: unsafe extern $abi fn(*mut c_void) -> Long,
            get_error_message: unsafe extern $abi fn(*mut c_void, *mut u8),
            start: unsafe extern $abi fn(*mut c_void) -> AsioError,
            stop: unsafe extern $abi fn(*mut c_void) -> AsioError,
            get_channels: unsafe extern $abi fn(*mut c_void, *mut Long, *mut Long) -> AsioError,
            get_latencies: unsafe extern $abi fn(*mut c_void, *mut Long, *mut Long) -> AsioError,
            get_buffer_size: unsafe extern $abi fn(
                *mut c_void,
                *mut Long,
                *mut Long,
                *mut Long,
                *mut Long,
            ) -> AsioError,
            can_sample_rate: unsafe extern $abi fn(*mut c_void, AsioSampleRate) -> AsioError,
            get_sample_rate: unsafe extern $abi fn(*mut c_void, *mut AsioSampleRate) -> AsioError,
            set_sample_rate: unsafe extern $abi fn(*mut c_void, AsioSampleRate) -> AsioError,
            get_clock_sources:
                unsafe extern $abi fn(*mut c_void, *mut c_void, *mut Long) -> AsioError,
            set_clock_source: unsafe extern $abi fn(*mut c_void, Long) -> AsioError,
            get_sample_position:
                unsafe extern $abi fn(*mut c_void, *mut AsioSamples, *mut AsioTimeStamp) -> AsioError,
            get_channel_info: unsafe extern $abi fn(*mut c_void, *mut AsioChannelInfo) -> AsioError,
            create_buffers: unsafe extern $abi fn(
                *mut c_void,
                *mut AsioBufferInfo,
                Long,
                Long,
                *mut AsioCallbacks,
            ) -> AsioError,
            dispose_buffers: unsafe extern $abi fn(*mut c_void) -> AsioError,
            control_panel: unsafe extern $abi fn(*mut c_void) -> AsioError,
            future: unsafe extern $abi fn(*mut c_void, Long, *mut c_void) -> AsioError,
            output_ready: unsafe extern $abi fn(*mut c_void) -> AsioError,
        }
    };
}
#[cfg(target_arch = "x86")]
define_caller!("stdcall", "thiscall");
#[cfg(not(target_arch = "x86"))]
define_caller!("system", "system");

/// A loaded downstream ASIO driver we forward to.
///
/// # Safety
/// The forwarding methods are `unsafe` for the IASIO calls they make: pointer
/// arguments must be valid for the call, and must outlive the stream wherever
/// ASIO says the driver retains them (`create_buffers`' callbacks). The object
/// itself stays valid as long as `self` does.
pub struct DownstreamDriver {
    remote: Option<crate::broker::Client>,
    obj: *mut c_void,
    name: String,
    // Track lifecycle so stop/dispose are idempotent — calling them twice (once
    // from the host teardown, once from Drop) crashes many hardware drivers.
    // Atomic (not `Cell`) so the handle is `Sync` and can live behind an `Arc`
    // shared between the control path and the driver object.
    started: AtomicBool,
    buffers: AtomicBool,
}

// SAFETY: the COM object is only *called* from the driver's single-threaded ASIO
// control path (and, for `get_sample_position`, from the downstream's realtime
// thread via the lock-free obj pointer cached in `ClockShared`). The lifecycle
// flags are atomic, so the handle is safe to share as `Arc<DownstreamDriver>`.
unsafe impl Send for DownstreamDriver {}
// SAFETY: as for Send.
unsafe impl Sync for DownstreamDriver {}

impl DownstreamDriver {
    /// The vtable pointer stored at offset 0 of the COM object.
    unsafe fn vtable(&self) -> *const IAsioCall {
        *(self.obj as *const *const IAsioCall)
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The raw COM object pointer, cached lock-free in `ClockShared` so the
    /// realtime `get_sample_position` forward never touches the driver mutex.
    /// Valid for the driver's whole lifetime (load → release).
    pub fn obj_ptr(&self) -> *mut c_void {
        if let Some(r) = &self.remote {
            return r.obj_ptr();
        }
        self.obj
    }

    /// Initialise a local vendor driver. A remote one has no object in this
    /// process (`obj` is null; the host initialised the hardware when the
    /// broker connected), so this fails rather than call through a null vtable.
    pub unsafe fn init(&self, sys: *mut c_void) -> AsioBool {
        if self.remote.is_some() || self.obj.is_null() {
            return ASIO_FALSE;
        }
        ((*self.vtable()).init)(self.obj, sys)
    }
    pub unsafe fn get_channels(&self, i: *mut Long, o: *mut Long) -> AsioError {
        if self.remote.is_some() {
            *i = 0;
            *o = 2;
            return ASE_OK;
        }
        ((*self.vtable()).get_channels)(self.obj, i, o)
    }
    pub unsafe fn get_latencies(&self, i: *mut Long, o: *mut Long) -> AsioError {
        if let Some(r) = &self.remote {
            let a = r.call("latency", 0.0);
            *i = a.values[0];
            *o = a.values[1];
            return a.code;
        }
        ((*self.vtable()).get_latencies)(self.obj, i, o)
    }
    pub unsafe fn get_buffer_size(
        &self,
        mn: *mut Long,
        mx: *mut Long,
        pf: *mut Long,
        gr: *mut Long,
    ) -> AsioError {
        if let Some(r) = &self.remote {
            let a = r.call("size", 0.0);
            *mn = a.values[0];
            *mx = a.values[1];
            *pf = a.values[2];
            *gr = a.values[3];
            return a.code;
        }
        ((*self.vtable()).get_buffer_size)(self.obj, mn, mx, pf, gr)
    }
    pub unsafe fn can_sample_rate(&self, r: AsioSampleRate) -> AsioError {
        if let Some(c) = &self.remote {
            return c.call("can_rate", r).code;
        }
        ((*self.vtable()).can_sample_rate)(self.obj, r)
    }
    pub unsafe fn get_sample_rate(&self, r: *mut AsioSampleRate) -> AsioError {
        if let Some(c) = &self.remote {
            let a = c.call("rate", 0.0);
            *r = a.rate;
            return a.code;
        }
        ((*self.vtable()).get_sample_rate)(self.obj, r)
    }
    pub unsafe fn set_sample_rate(&self, r: AsioSampleRate) -> AsioError {
        if let Some(c) = &self.remote {
            return c.call("set_rate", r).code;
        }
        ((*self.vtable()).set_sample_rate)(self.obj, r)
    }
    pub unsafe fn get_channel_info(&self, info: *mut AsioChannelInfo) -> AsioError {
        if self.remote.is_some() {
            let i = &mut *info;
            if i.isInput != 0 || !(0..2).contains(&i.channel) {
                return ASE_InvalidParameter;
            }
            i.sample_type = ASIOSTInt32LSB;
            i.isActive = self.buffers.load(Ordering::Acquire) as i32;
            i.channelGroup = 0;
            write_cstr(
                &mut i.name,
                if i.channel == 0 {
                    "Marquee Left"
                } else {
                    "Marquee Right"
                },
            );
            return ASE_OK;
        }
        ((*self.vtable()).get_channel_info)(self.obj, info)
    }
    pub unsafe fn create_buffers(
        &self,
        infos: *mut AsioBufferInfo,
        nc: Long,
        bs: Long,
        cbs: *mut AsioCallbacks,
    ) -> AsioError {
        let r = if let Some(c) = &self.remote {
            c.create_buffers(infos, nc, bs, cbs)
        } else {
            ((*self.vtable()).create_buffers)(self.obj, infos, nc, bs, cbs)
        };
        if r == ASE_OK {
            self.buffers.store(true, Ordering::Release);
        }
        r
    }
    pub unsafe fn dispose_buffers(&self) -> AsioError {
        if !self.buffers.load(Ordering::Acquire) {
            return ASE_OK; // already disposed — don't double-dispose
        }
        let r = if let Some(c) = &self.remote {
            c.dispose()
        } else {
            ((*self.vtable()).dispose_buffers)(self.obj)
        };
        if r == ASE_OK {
            self.buffers.store(false, Ordering::Release);
        }
        r
    }
    pub unsafe fn start(&self) -> AsioError {
        let r = if let Some(c) = &self.remote {
            c.start()
        } else {
            ((*self.vtable()).start)(self.obj)
        };
        if r == ASE_OK {
            self.started.store(true, Ordering::Release);
        }
        r
    }
    pub unsafe fn stop(&self) -> AsioError {
        if !self.started.load(Ordering::Acquire) {
            return ASE_OK; // not running — don't double-stop
        }
        let r = if let Some(c) = &self.remote {
            c.stop()
        } else {
            ((*self.vtable()).stop)(self.obj)
        };
        if r == ASE_OK {
            self.started.store(false, Ordering::Release);
        }
        r
    }
    pub unsafe fn control_panel(&self) -> AsioError {
        if let Some(c) = &self.remote {
            return c.call("panel", 0.0).code;
        }
        ((*self.vtable()).control_panel)(self.obj)
    }
    pub unsafe fn output_ready(&self) -> AsioError {
        // Client buffers are published only after the callback (including gain
        // and mirror processing) finishes. Do not advertise early pickup.
        if self.remote.is_some() {
            return ASE_NotPresent;
        }
        ((*self.vtable()).output_ready)(self.obj)
    }
}

impl Drop for DownstreamDriver {
    fn drop(&mut self) {
        // SAFETY: a local `obj` is a live COM object holding the one reference
        // load_local took, released exactly once here. stop/dispose are guarded
        // by the lifecycle flags, so they never repeat a call the driver saw.
        unsafe {
            // Idempotent: no-ops if the host already stopped/disposed us.
            let _ = self.stop();
            let _ = self.dispose_buffers();
            if self.remote.is_none() {
                ((*self.vtable()).release)(self.obj);
            }
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Read `HKLM\SOFTWARE\ASIO\<name>\CLSID` and parse the GUID.
/// 32-bit builds check their native `WOW6432Node` view first, then fall back to the 64-bit view.
unsafe fn lookup_clsid(name: &str) -> Result<GUID, String> {
    let key_path = wide(&format!("SOFTWARE\\ASIO\\{name}"));
    let views: &[u32] = if cfg!(target_arch = "x86") {
        &[0, KEY_WOW64_64KEY]
    } else {
        &[KEY_WOW64_64KEY]
    };
    let mut hkey: HKEY = std::ptr::null_mut();
    let mut found = false;
    for &view in views {
        if RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            key_path.as_ptr(),
            0,
            KEY_READ | view,
            &mut hkey,
        ) == 0
        {
            found = true;
            break;
        }
    }
    if !found {
        return Err(format!("ASIO driver '{name}' not found in registry"));
    }
    let mut buf = [0u16; 128];
    let mut ty: u32 = 0;
    let mut len: u32 = (buf.len() * 2) as u32;
    let rc = RegQueryValueExW(
        hkey,
        wide("CLSID").as_ptr(),
        std::ptr::null(),
        &mut ty,
        buf.as_mut_ptr() as *mut u8,
        &mut len,
    );
    RegCloseKey(hkey);
    if rc != 0 || ty != REG_SZ {
        return Err(format!("ASIO driver '{name}' has no CLSID value"));
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    parse_guid(&s)
}

fn parse_guid(s: &str) -> Result<GUID, String> {
    let hex = s.trim().trim_start_matches('{').trim_end_matches('}');
    let parts: Vec<&str> = hex.split('-').collect();
    if parts.len() != 5 {
        return Err(format!("bad CLSID {s:?}"));
    }
    let p = |x: &str| u64::from_str_radix(x, 16).map_err(|_| format!("bad CLSID {s:?}"));
    let data1 = p(parts[0])? as u32;
    let data2 = p(parts[1])? as u16;
    let data3 = p(parts[2])? as u16;
    let d45 = format!("{}{}", parts[3], parts[4]);
    if d45.len() != 16 {
        return Err(format!("bad CLSID {s:?}"));
    }
    let mut data4 = [0u8; 8];
    for (i, b) in data4.iter_mut().enumerate() {
        *b = u8::from_str_radix(&d45[i * 2..i * 2 + 2], 16)
            .map_err(|_| format!("bad CLSID {s:?}"))?;
    }
    Ok(GUID {
        data1,
        data2,
        data3,
        data4,
    })
}

/// Load and `init` a downstream driver by its registered name.
pub fn load(name: &str, log: &Logger) -> Result<DownstreamDriver, String> {
    if name.is_empty() || name.eq_ignore_ascii_case(marquee_asio_shared::DRIVER_NAME) {
        return Err("select a hardware ASIO driver".into());
    }
    let remote = crate::broker::Client::connect(name)?;
    log.info(&format!(
        "hardware ASIO '{name}' owned by isolated audio host"
    ));
    Ok(DownstreamDriver {
        remote: Some(remote),
        obj: std::ptr::null_mut(),
        name: name.into(),
        started: AtomicBool::new(false),
        buffers: AtomicBool::new(false),
    })
}

/// Only the separate hardware owner may instantiate the vendor COM object.
pub(crate) fn load_local(name: &str, log: &Logger) -> Result<DownstreamDriver, String> {
    if name.is_empty()
        || name.eq_ignore_ascii_case(marquee_asio_shared::DRIVER_NAME)
        || name.contains('\\')
        || name.contains('\0')
    {
        return Err("invalid downstream ASIO driver name".into());
    }
    // SAFETY: `clsid` and `obj` are locals that outlive each call; `obj` is used
    // only after CoCreateInstance succeeded and set it. From then on it is owned
    // by `driver`, whose Drop releases it on every exit path (init failure too).
    unsafe {
        let clsid = lookup_clsid(name)?;
        let mut obj: *mut c_void = std::ptr::null_mut();
        // ASIO's wart: the driver is created with its CLSID used as the IID too.
        let mut hr = CoCreateInstance(
            &clsid,
            std::ptr::null_mut(),
            CLSCTX_INPROC_SERVER,
            &clsid,
            &mut obj,
        );
        // A real ASIO host has already initialized COM (STA) on this thread; if
        // not (0x800401F0 CO_E_NOTINITIALIZED), do it ourselves and retry. ASIO
        // drivers are apartment-threaded, so we must use STA — an MTA thread gets
        // E_NOINTERFACE. We leave COM initialized; the driver needs it.
        if hr as u32 == 0x8004_01F0 {
            let _ = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            hr = CoCreateInstance(
                &clsid,
                std::ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &clsid,
                &mut obj,
            );
        }
        if hr < 0 || obj.is_null() {
            return Err(format!(
                "CoCreateInstance('{name}') failed: 0x{:08X}",
                hr as u32
            ));
        }
        let driver = DownstreamDriver {
            remote: None,
            obj,
            name: name.to_string(),
            started: AtomicBool::new(false),
            buffers: AtomicBool::new(false),
        };
        // Most drivers want the app's main window; the desktop window is fine.
        if driver.init(std::ptr::null_mut()) != ASIO_TRUE {
            return Err(format!("downstream '{name}' init() failed"));
        }
        log.info(&format!("downstream ASIO '{name}' initialized"));
        Ok(driver)
    }
}

// ---- Loopback tap via proxy callbacks ----

/// Published to the callback trampolines. Built at create_buffers, cleared at
/// dispose. Read from the downstream's realtime thread.
pub struct Router {
    game_callbacks: AsioCallbacks,
    /// Downstream buffer halves (`[half0, half1]`) for each **output** channel,
    /// in the order the host asked for them. Inputs are excluded: they are the
    /// hardware's data, not ours to scale. The loopback taps the first two.
    channels: Vec<[*mut c_void; 2]>,
    sample_type: Long,
    frames: usize,
    /// `None` when the OBS mirror is off; the tap still runs for the volume pass.
    loopback: Option<Arc<SpscRing<[f32; 2]>>>,
    /// Live gains from the launcher. `None` if the shared block couldn't be
    /// opened, in which case the `fallback_*` values from `asio.json` stand.
    volume: Option<VolumeShare>,
    fallback_output: f32,
    fallback_loopback: f32,
    /// Previous gains (`f32::to_bits`), used to linearly ramp across buffer
    /// boundaries on slider moves without zipper clicks.
    last_output_gain: AtomicU32,
    last_loopback_gain: AtomicU32,
}

impl Router {
    /// Gain for the audio the player hears. One relaxed atomic load.
    fn output_gain(&self) -> f32 {
        self.volume
            .as_ref()
            .map_or(self.fallback_output, |v| v.output_gain())
    }
    /// Gain for the OBS mirror feed, independent of the output gain.
    fn loopback_gain(&self) -> f32 {
        self.volume
            .as_ref()
            .map_or(self.fallback_loopback, |v| v.loopback_gain())
    }
}

// SAFETY: a Router is immutable once published. Its raw channel pointers are
// the downstream's buffers, and they are only dereferenced from bufferSwitch on
// the downstream's realtime thread, one call at a time. Driver::dispose_buffers
// stops the stream (no more callbacks) before those buffers are freed and the
// Router is unpublished and dropped. The rest is Send + Sync already.
unsafe impl Send for Router {}
// SAFETY: as for Send.
unsafe impl Sync for Router {}

static ACTIVE: AtomicPtr<Router> = AtomicPtr::new(std::ptr::null_mut());

/// Build the `ASIOCallbacks` to hand the downstream when a loopback tap is
/// active: our tapping trampolines in place of the host's buffer-switch
/// callbacks, everything else forwarded verbatim.
///
/// `bufferSwitchTimeInfo` is wrapped **only if the host supplied one**. A null
/// slot is the ASIO convention for "unsupported", so nulling a slot the host
/// does provide is fatal: bm2dx's `asioMessage` answers 1 to
/// `kAsioSupportsTimeInfo`, at which point the downstream driver switches to
/// `bufferSwitchTimeInfo` and calls straight into the null pointer (observed:
/// Focusrite crashes shortly after start, but only with loopback enabled).
/// spice2x's `WrappedAsio` makes the same conditional choice — its comment notes
/// the driver expects these non-null (asio_proxy.cpp:605-612).
pub fn proxy_callbacks_for_tap(game: AsioCallbacks) -> AsioCallbacks {
    AsioCallbacks {
        bufferSwitch: Some(proxy_buffer_switch),
        sampleRateDidChange: game.sampleRateDidChange,
        asioMessage: game.asioMessage,
        bufferSwitchTimeInfo: game
            .bufferSwitchTimeInfo
            .map(|_| proxy_buffer_switch_time_info as BufferSwitchTimeInfoFn),
    }
}

/// Build the tap router with the (now known) downstream buffer pointers and
/// publish it to the trampoline. The returned box must outlive the running
/// stream; call [`clear_tap`] before dropping it.
#[allow(clippy::too_many_arguments)]
pub fn publish_router(
    game_callbacks: AsioCallbacks,
    channels: Vec<[*mut c_void; 2]>,
    sample_type: Long,
    frames: usize,
    loopback: Option<Arc<SpscRing<[f32; 2]>>>,
    volume: Option<VolumeShare>,
    fallback_output: f32,
    fallback_loopback: f32,
) -> Box<Router> {
    let init_out = volume.as_ref().map_or(fallback_output, |v| v.output_gain());
    let init_lb = volume
        .as_ref()
        .map_or(fallback_loopback, |v| v.loopback_gain());
    let router = Box::new(Router {
        game_callbacks,
        channels,
        sample_type,
        frames,
        loopback,
        volume,
        fallback_output,
        fallback_loopback,
        last_output_gain: AtomicU32::new(init_out.to_bits()),
        last_loopback_gain: AtomicU32::new(init_lb.to_bits()),
    });
    ACTIVE.store(
        router.as_ref() as *const Router as *mut Router,
        Ordering::Release,
    );
    router
}

/// Detach the tap (call before dropping the router). Idempotent.
pub fn clear_tap() {
    ACTIVE.store(std::ptr::null_mut(), Ordering::Release);
}

/// Forward `getSamplePosition` straight to a downstream COM object by raw
/// pointer, without any Rust-side locking. The game polls this on the downstream
/// realtime thread inside every `bufferSwitch`, so it must never take the driver
/// mutex (doing so deadlocks against a control thread mid-`stop`). `obj` comes
/// from the lock-free pointer cached in `ClockShared`, valid for the driver's
/// lifetime.
pub unsafe fn call_get_sample_position(
    obj: *mut c_void,
    spos: *mut AsioSamples,
    tstamp: *mut AsioTimeStamp,
) -> AsioError {
    let vt = *(obj as *const *const IAsioCall);
    ((*vt).get_sample_position)(obj, spos, tstamp)
}

#[cfg(target_arch = "x86")]
unsafe extern "C" fn proxy_buffer_switch(idx: Long, direct: AsioBool) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tap(idx, direct)));
}
#[cfg(not(target_arch = "x86"))]
unsafe extern "system" fn proxy_buffer_switch(idx: Long, direct: AsioBool) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| tap(idx, direct)));
}

#[cfg(target_arch = "x86")]
unsafe extern "C" fn proxy_buffer_switch_time_info(
    params: *mut AsioTime,
    idx: Long,
    direct: AsioBool,
) -> *mut AsioTime {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tap_time_info(params, idx, direct)
    }))
    .unwrap_or(params)
}
#[cfg(not(target_arch = "x86"))]
unsafe extern "system" fn proxy_buffer_switch_time_info(
    params: *mut AsioTime,
    idx: Long,
    direct: AsioBool,
) -> *mut AsioTime {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tap_time_info(params, idx, direct)
    }))
    .unwrap_or(params)
}

unsafe fn tap(idx: Long, direct: AsioBool) {
    let router = ACTIVE.load(Ordering::Acquire);
    if router.is_null() {
        return;
    }
    let r = &*router;
    // 1. Let the game fill the downstream buffers for this half (zero-copy).
    if let Some(bs) = r.game_callbacks.bufferSwitch {
        bs(idx, direct);
    }
    // 2. Tap and scale what it just wrote.
    process_filled(r, idx);
}

/// Everything we do to the downstream's buffers once the game has filled them.
///
/// Order matters: the loopback copy happens **before** the output gain is
/// applied, so the two sliders are independent — turning down what you hear
/// leaves the level OBS records untouched.
unsafe fn process_filled(r: &Router, idx: Long) {
    copy_to_loopback(r, idx);

    let target = r.output_gain();
    let start = f32::from_bits(r.last_output_gain.swap(target.to_bits(), Ordering::Relaxed));
    if start == UNITY_GAIN && target == UNITY_GAIN {
        return; // unity: leave the passthrough genuinely zero-copy
    }
    let half = idx.clamp(0, 1) as usize;
    for ch in &r.channels {
        scale_in_place_ramp(ch[half], r.frames, r.sample_type, start, target);
    }
}

/// Multiply one channel's buffer in place with constant gain (used in tests).
#[cfg(test)]
unsafe fn scale_in_place(base: *mut c_void, frames: usize, sample_type: Long, gain: f32) {
    scale_in_place_ramp(base, frames, sample_type, gain, gain);
}

#[inline]
fn ramp_gain(start: f32, target: f32, i: usize, ramp_len: usize) -> f32 {
    if start == target || i >= ramp_len || ramp_len == 0 {
        target
    } else {
        start + (target - start) * ((i + 1) as f32 / ramp_len as f32)
    }
}

/// Multiply one channel's buffer in place, linearly ramping from `start_gain`
/// to `target_gain` across the first up to 128 samples to prevent zipper clicks.
///
/// Every branch clamps to the format's full scale, because gains above unity are
/// allowed (see `volume::MAX_GAIN`). Without it a boosted sample would *wrap* —
/// `as i32` on an out-of-range float saturates in Rust, but the narrower integer
/// formats would fold a loud positive peak into a loud negative one, which is far
/// uglier than clipping.
unsafe fn scale_in_place_ramp(
    base: *mut c_void,
    frames: usize,
    sample_type: Long,
    start_gain: f32,
    target_gain: f32,
) {
    if base.is_null() {
        return;
    }
    let ramp = frames.min(128);
    match sample_type {
        x if x == ASIOSTInt32LSB => {
            let p = base as *mut i32;
            for i in 0..frames {
                let gain = ramp_gain(start_gain, target_gain, i, ramp);
                let v = *p.add(i) as f64 * gain as f64;
                *p.add(i) = v.clamp(i32::MIN as f64, i32::MAX as f64) as i32;
            }
        }
        x if x == ASIOSTInt16LSB => {
            let p = base as *mut i16;
            for i in 0..frames {
                let gain = ramp_gain(start_gain, target_gain, i, ramp);
                let v = *p.add(i) as f32 * gain;
                *p.add(i) = v.clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            }
        }
        x if x == ASIOSTFloat32LSB => {
            let p = base as *mut f32;
            for i in 0..frames {
                let gain = ramp_gain(start_gain, target_gain, i, ramp);
                *p.add(i) = (*p.add(i) * gain).clamp(-1.0, 1.0);
            }
        }
        x if x == ASIOSTInt24LSB => {
            // Three little-endian bytes per sample: sign-extend, scale, write back.
            const MAX24: f32 = 8_388_607.0; // 0x7FFFFF
            const MIN24: f32 = -8_388_608.0; // -0x800000
            let p = base as *mut u8;
            for i in 0..frames {
                let gain = ramp_gain(start_gain, target_gain, i, ramp);
                let q = p.add(i * 3);
                let mut v = *q as i32 | ((*q.add(1) as i32) << 8) | ((*q.add(2) as i32) << 16);
                if v & 0x0080_0000 != 0 {
                    v |= !0x00FF_FFFF;
                }
                let scaled = (v as f32 * gain).clamp(MIN24, MAX24) as i32;
                *q = scaled as u8;
                *q.add(1) = (scaled >> 8) as u8;
                *q.add(2) = (scaled >> 16) as u8;
            }
        }
        _ => {}
    }
}

/// The time-info flavour of [`tap`]. Drivers that got a `1` from the host's
/// `asioMessage(kAsioSupportsTimeInfo)` call this *instead of* `bufferSwitch`,
/// so the tap has to exist on both paths or loopback silently captures nothing.
unsafe fn tap_time_info(params: *mut AsioTime, idx: Long, direct: AsioBool) -> *mut AsioTime {
    let router = ACTIVE.load(Ordering::Acquire);
    if router.is_null() {
        return core::ptr::null_mut();
    }
    let r = &*router;
    // We only install this trampoline when the host has a time-info callback, so
    // this is the normal path; fall back to plain bufferSwitch defensively.
    let ret = match r.game_callbacks.bufferSwitchTimeInfo {
        Some(f) => f(params, idx, direct),
        None => {
            if let Some(bs) = r.game_callbacks.bufferSwitch {
                bs(idx, direct);
            }
            core::ptr::null_mut()
        }
    };
    process_filled(r, idx);
    ret
}

/// Queue the freshly filled stereo pair into the loopback ring as f32 frames,
/// at the loopback gain. Runs on the downstream's realtime thread. The ring is
/// lock-free, so the mirror thread can never block audio; when the mirror falls
/// behind and the ring fills, the rest of this buffer is dropped.
unsafe fn copy_to_loopback(r: &Router, idx: Long) {
    let target = r.loopback_gain();
    let start = f32::from_bits(
        r.last_loopback_gain
            .swap(target.to_bits(), Ordering::Relaxed),
    );
    let Some(loopback) = r.loopback.as_ref() else {
        return; // mirror off — the tap is only here for the volume pass
    };
    let half = idx.clamp(0, 1) as usize;
    let frames = r.frames;
    let ramp = frames.min(128);
    let l = r.channels.first().map(|c| c[half]);
    let rr = r.channels.get(1).map(|c| c[half]);
    // A stack chunk keeps the callback allocation-free and pushes in bulk.
    let mut chunk = [[0f32; 2]; 64];
    let mut f = 0;
    while f < frames {
        let n = (frames - f).min(chunk.len());
        for (i, pair) in chunk[..n].iter_mut().enumerate() {
            let gain = ramp_gain(start, target, f + i, ramp);
            // Clamped: the mirror stream is float32, and a boosted sample handed
            // to WASAPI beyond ±1.0 is undefined rather than merely loud.
            *pair = [
                (sample_to_f32(l, f + i, r.sample_type) * gain).clamp(-1.0, 1.0),
                (sample_to_f32(rr, f + i, r.sample_type) * gain).clamp(-1.0, 1.0),
            ];
        }
        if loopback.push(&chunk[..n]) < n {
            break; // full: the mirror is behind, drop the rest of this buffer
        }
        f += n;
    }
}

#[inline]
unsafe fn sample_to_f32(base: Option<*mut c_void>, frame: usize, sample_type: Long) -> f32 {
    let Some(base) = base else { return 0.0 };
    if base.is_null() {
        return 0.0;
    }
    match sample_type {
        x if x == ASIOSTInt32LSB => {
            let p = (base as *const i32).add(frame);
            // Divide by 2^31 so i32::MIN maps to -1.0 and i32::MAX to just under +1.0.
            (*p as f64 / 2_147_483_648.0_f64) as f32
        }
        x if x == ASIOSTInt16LSB => {
            let p = (base as *const i16).add(frame);
            (*p) as f32 / 32_768.0
        }
        x if x == ASIOSTFloat32LSB => {
            let p = (base as *const f32).add(frame);
            *p
        }
        x if x == ASIOSTInt24LSB => {
            // 3 bytes little-endian, sign-extended, normalized.
            let p = (base as *const u8).add(frame * 3);
            let b0 = *p as i32;
            let b1 = *p.add(1) as i32;
            let b2 = *p.add(2) as i32;
            let mut v = b0 | (b1 << 8) | (b2 << 16);
            if v & 0x0080_0000 != 0 {
                v |= !0x00FF_FFFF;
            }
            v as f32 / 8_388_608.0
        }
        _ => 0.0,
    }
}

/// Test-only fakes: a minimal downstream COM object whose `getSamplePosition`
/// writes fixed sentinels, used to exercise the lock-free forwarding path without
/// a real hardware driver. x64 only (the vtable calling convention is `system`).
#[cfg(all(test, not(target_arch = "x86")))]
pub(crate) mod test_support {
    use super::*;

    pub(crate) const FAKE_POS: u64 = 42;
    pub(crate) const FAKE_TIME: u64 = 99;

    unsafe extern "system" fn fake_gsp(
        _o: *mut c_void,
        s: *mut AsioSamples,
        t: *mut AsioTimeStamp,
    ) -> AsioError {
        *s = AsioSamples::from_u64(FAKE_POS);
        *t = AsioSamples::from_u64(FAKE_TIME);
        ASE_OK
    }

    /// Leak a fake COM object (vtable + object header) and return its pointer.
    /// `get_sample_position` sits at vtable slot 17. Leaked memory is fine in tests.
    pub(crate) fn fake_downstream_obj() -> *mut c_void {
        let mut vt = Box::new([core::ptr::null::<c_void>(); 24]);
        vt[17] = fake_gsp as *const c_void;
        let vt_ptr: *const IAsioCall = Box::into_raw(vt) as *const IAsioCall;
        // The object's first word is the vtable pointer.
        Box::into_raw(Box::new(vt_ptr)) as *mut c_void
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_without_a_local_object_fails_instead_of_crashing() {
        let d = DownstreamDriver {
            remote: None,
            obj: std::ptr::null_mut(),
            name: "none".into(),
            started: AtomicBool::new(false),
            buffers: AtomicBool::new(false),
        };
        // SAFETY: init must not touch the (null) object; that is the test.
        assert_eq!(unsafe { d.init(std::ptr::null_mut()) }, ASIO_FALSE);
        // Drop would release through the null object; there is nothing to free.
        std::mem::forget(d);
    }

    #[cfg(not(target_arch = "x86"))]
    #[test]
    fn failed_hardware_cleanup_is_retried() {
        #[repr(C)]
        struct Fake {
            vt: *const *const c_void,
            stops: u32,
            disposes: u32,
        }
        unsafe extern "system" fn stop(p: *mut c_void) -> i32 {
            let f = &mut *p.cast::<Fake>();
            f.stops += 1;
            if f.stops == 1 {
                ASE_HWMalfunction
            } else {
                ASE_OK
            }
        }
        unsafe extern "system" fn dispose(p: *mut c_void) -> i32 {
            let f = &mut *p.cast::<Fake>();
            f.disposes += 1;
            if f.disposes == 1 {
                ASE_HWMalfunction
            } else {
                ASE_OK
            }
        }
        unsafe extern "system" fn release(_p: *mut c_void) -> u32 {
            0
        }
        let mut table = [std::ptr::null(); 24];
        table[2] = release as *const c_void;
        table[8] = stop as *const c_void;
        table[20] = dispose as *const c_void;
        let mut fake = Fake {
            vt: table.as_ptr(),
            stops: 0,
            disposes: 0,
        };
        let ds = DownstreamDriver {
            remote: None,
            obj: (&mut fake as *mut Fake).cast(),
            name: "test".into(),
            started: AtomicBool::new(true),
            buffers: AtomicBool::new(true),
        };
        unsafe {
            assert_eq!(ds.stop(), ASE_HWMalfunction);
            assert_eq!(ds.stop(), ASE_OK);
            assert_eq!(ds.stop(), ASE_OK);
            assert_eq!(ds.dispose_buffers(), ASE_HWMalfunction);
            assert_eq!(ds.dispose_buffers(), ASE_OK);
            assert_eq!(ds.dispose_buffers(), ASE_OK);
        }
        drop(ds);
        assert_eq!(fake.stops, 2);
        assert_eq!(fake.disposes, 2);
    }

    #[cfg(not(target_arch = "x86"))]
    #[test]
    fn call_get_sample_position_forwards_via_vtable() {
        unsafe {
            let obj = test_support::fake_downstream_obj();
            let mut s = AsioSamples::default();
            let mut t = AsioTimeStamp::default();
            let rc = call_get_sample_position(obj, &mut s, &mut t);
            assert_eq!(rc, ASE_OK);
            assert_eq!(s.to_u64(), test_support::FAKE_POS);
            assert_eq!(t.to_u64(), test_support::FAKE_TIME);
        }
    }

    /// Regression guard for the loopback-only crash: the tap must wrap the
    /// host's `bufferSwitchTimeInfo` rather than null it. bm2dx answers 1 to
    /// `kAsioSupportsTimeInfo`, so a downstream driver that sees a non-null slot
    /// at createBuffers time will call it — nulling it means calling 0x0.
    #[cfg(not(target_arch = "x86"))]
    #[test]
    fn tap_callbacks_preserve_time_info_availability() {
        unsafe extern "system" fn bs(_i: Long, _d: AsioBool) {}
        unsafe extern "system" fn bsti(p: *mut AsioTime, _i: Long, _d: AsioBool) -> *mut AsioTime {
            p
        }
        unsafe extern "system" fn msg(_s: Long, _v: Long, _m: *mut c_void, _o: *mut f64) -> Long {
            1
        }

        let mut game = AsioCallbacks {
            bufferSwitch: Some(bs),
            sampleRateDidChange: None,
            asioMessage: Some(msg),
            bufferSwitchTimeInfo: Some(bsti),
        };

        // Host supports time info → we must hand the downstream a non-null slot.
        let proxied = proxy_callbacks_for_tap(game);
        assert!(proxied.bufferSwitch.is_some());
        assert!(proxied.bufferSwitchTimeInfo.is_some());
        // ...and it must be OUR trampoline, not the host's (or the tap is skipped).
        assert_ne!(
            proxied.bufferSwitchTimeInfo.unwrap() as usize,
            bsti as BufferSwitchTimeInfoFn as usize
        );
        // asioMessage is forwarded untouched — the host owns that conversation.
        assert_eq!(
            proxied.asioMessage.unwrap() as usize,
            msg as AsioMessageFn as usize
        );

        // Host has no time-info callback → the slot stays null (ASIO's way of
        // saying "unsupported"); wrapping it would claim support we can't back.
        game.bufferSwitchTimeInfo = None;
        assert!(proxy_callbacks_for_tap(game).bufferSwitchTimeInfo.is_none());
    }

    /// The tap reads the *downstream's* buffers, whose sample format is whatever
    /// that driver advertises — so every branch has to normalize to the same
    /// -1.0..=1.0 range the loopback ring expects.
    #[test]
    fn sample_to_f32_normalizes_each_format() {
        unsafe {
            let i32s = [i32::MAX, i32::MIN, 0i32];
            let p = i32s.as_ptr() as *mut c_void;
            assert!((sample_to_f32(Some(p), 0, ASIOSTInt32LSB) - 1.0).abs() < 1e-6);
            assert!((sample_to_f32(Some(p), 1, ASIOSTInt32LSB) + 1.0).abs() < 1e-6);
            assert_eq!(sample_to_f32(Some(p), 2, ASIOSTInt32LSB), 0.0);

            let i16s = [i16::MAX, i16::MIN];
            let p = i16s.as_ptr() as *mut c_void;
            assert!((sample_to_f32(Some(p), 0, ASIOSTInt16LSB) - 1.0).abs() < 1e-4);
            assert!((sample_to_f32(Some(p), 1, ASIOSTInt16LSB) + 1.0).abs() < 1e-6);

            let f32s = [0.5f32, -0.25];
            let p = f32s.as_ptr() as *mut c_void;
            assert_eq!(sample_to_f32(Some(p), 0, ASIOSTFloat32LSB), 0.5);
            assert_eq!(sample_to_f32(Some(p), 1, ASIOSTFloat32LSB), -0.25);

            // 24-bit: three little-endian bytes, sign-extended. 0x7FFFFF = +FS.
            let i24s: [u8; 6] = [0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80];
            let p = i24s.as_ptr() as *mut c_void;
            assert!((sample_to_f32(Some(p), 0, ASIOSTInt24LSB) - 1.0).abs() < 1e-6);
            assert!((sample_to_f32(Some(p), 1, ASIOSTInt24LSB) + 1.0).abs() < 1e-6);

            // A null/absent channel is silence, never a deref.
            assert_eq!(sample_to_f32(None, 0, ASIOSTInt32LSB), 0.0);
            assert_eq!(
                sample_to_f32(Some(core::ptr::null_mut()), 0, ASIOSTInt32LSB),
                0.0
            );
        }
    }

    /// The volume pass writes back into the *downstream driver's* buffers, so
    /// each format has to be scaled and re-encoded in place correctly.
    #[test]
    fn scale_in_place_attenuates_each_format() {
        unsafe {
            let mut i32s = [i32::MAX, i32::MIN, 0i32];
            scale_in_place(i32s.as_mut_ptr() as *mut c_void, 3, ASIOSTInt32LSB, 0.5);
            assert!((i32s[0] as f64 / i32::MAX as f64 - 0.5).abs() < 1e-6);
            assert!((i32s[1] as f64 / i32::MIN as f64 - 0.5).abs() < 1e-6);
            assert_eq!(i32s[2], 0);

            let mut i16s = [1000i16, -1000];
            scale_in_place(i16s.as_mut_ptr() as *mut c_void, 2, ASIOSTInt16LSB, 0.5);
            assert_eq!(i16s, [500, -500]);

            let mut f32s = [1.0f32, -0.5];
            scale_in_place(f32s.as_mut_ptr() as *mut c_void, 2, ASIOSTFloat32LSB, 0.25);
            assert_eq!(f32s, [0.25, -0.125]);

            // 24-bit: +0x400000 (half scale) and -0x400000, little-endian.
            let mut i24s: [u8; 6] = [0x00, 0x00, 0x40, 0x00, 0x00, 0xC0];
            scale_in_place(i24s.as_mut_ptr() as *mut c_void, 2, ASIOSTInt24LSB, 0.5);
            let read = |b: &[u8]| {
                let mut v = b[0] as i32 | ((b[1] as i32) << 8) | ((b[2] as i32) << 16);
                if v & 0x0080_0000 != 0 {
                    v |= !0x00FF_FFFF;
                }
                v
            };
            assert_eq!(read(&i24s[0..3]), 0x0020_0000);
            assert_eq!(read(&i24s[3..6]), -0x0020_0000);

            // A null channel pointer must be ignored, not dereferenced.
            scale_in_place(core::ptr::null_mut(), 64, ASIOSTInt32LSB, 0.5);
        }
    }

    /// Boost must clip, never wrap. A sample folded from a loud positive peak to
    /// a loud negative one is far worse than a clipped one, and the narrow
    /// integer formats are where that would happen.
    #[test]
    fn scale_in_place_clips_on_boost() {
        unsafe {
            let mut i32s = [i32::MAX, i32::MIN, i32::MAX / 2];
            scale_in_place(i32s.as_mut_ptr() as *mut c_void, 3, ASIOSTInt32LSB, 2.0);
            assert_eq!(i32s[0], i32::MAX, "positive peak must saturate");
            assert_eq!(i32s[1], i32::MIN, "negative peak must saturate");
            assert!(i32s[2] > 0, "half scale doubled must stay positive");

            let mut i16s = [i16::MAX, i16::MIN, 1000];
            scale_in_place(i16s.as_mut_ptr() as *mut c_void, 3, ASIOSTInt16LSB, 2.0);
            assert_eq!(i16s, [i16::MAX, i16::MIN, 2000]);

            let mut f32s = [0.8f32, -0.8, 0.25];
            scale_in_place(f32s.as_mut_ptr() as *mut c_void, 3, ASIOSTFloat32LSB, 2.0);
            assert_eq!(f32s, [1.0, -1.0, 0.5]);

            // 24-bit: +0x7FFFFF and -0x800000 doubled must stay at the rails.
            let mut i24s: [u8; 6] = [0xFF, 0xFF, 0x7F, 0x00, 0x00, 0x80];
            scale_in_place(i24s.as_mut_ptr() as *mut c_void, 2, ASIOSTInt24LSB, 2.0);
            let read = |b: &[u8]| {
                let mut v = b[0] as i32 | ((b[1] as i32) << 8) | ((b[2] as i32) << 16);
                if v & 0x0080_0000 != 0 {
                    v |= !0x00FF_FFFF;
                }
                v
            };
            assert_eq!(read(&i24s[0..3]), 0x007F_FFFF);
            assert_eq!(read(&i24s[3..6]), -0x0080_0000);
        }
    }

    /// Unity gain must leave the passthrough untouched — the point of skipping
    /// the pass is that a user who never moves the slider keeps true zero-copy.
    #[test]
    fn unity_gain_leaves_samples_untouched() {
        let mut buf = [12345i32, -6789, 0];
        let before = buf;
        let r = Router {
            game_callbacks: AsioCallbacks {
                bufferSwitch: None,
                sampleRateDidChange: None,
                asioMessage: None,
                bufferSwitchTimeInfo: None,
            },
            channels: vec![[buf.as_mut_ptr() as *mut c_void, core::ptr::null_mut()]],
            sample_type: ASIOSTInt32LSB,
            frames: 3,
            loopback: None,
            volume: None,
            fallback_output: 1.0,
            fallback_loopback: 1.0,
            last_output_gain: AtomicU32::new(UNITY_GAIN.to_bits()),
            last_loopback_gain: AtomicU32::new(UNITY_GAIN.to_bits()),
        };
        unsafe { process_filled(&r, 0) };
        assert_eq!(buf, before);
    }

    #[test]
    fn parses_braced_guid() {
        let g = parse_guid("{393A0064-0A6C-4D70-8AE9-1995424B962E}").unwrap();
        assert_eq!(g.data1, 0x393A_0064);
        assert_eq!(g.data2, 0x0A6C);
        assert_eq!(g.data4, [0x8A, 0xE9, 0x19, 0x95, 0x42, 0x4B, 0x96, 0x2E]);
    }

    #[test]
    fn rejects_malformed_guid() {
        assert!(parse_guid("not-a-guid").is_err());
        assert!(parse_guid("{1234}").is_err());
    }
}
