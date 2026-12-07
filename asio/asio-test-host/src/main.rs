//! Dev-only ASIO host harness for the Marquee ASIO driver.
//!
//! It deliberately re-declares the ASIO ABI *independently* from the driver
//! crate: if the two disagree about vtable slot order or calling convention, the
//! protocol run crashes or asserts here — on a controlled test bench — instead
//! of inside a real game.
//!
//! It mimics bm2dx's callback surface deliberately: it supplies a
//! `bufferSwitchTimeInfo` and answers 1 to `kAsioSupportsTimeInfo`, because a
//! downstream driver then calls that callback *instead of* `bufferSwitch`. A
//! harness without it silently misses bugs on the path the real game uses.
//!
//! Usage: `cargo run -p asio-test-host -- [path-to-dll] [run-seconds]`
//!
//! Volume writes are opt-in with `--volume-sweep`. `--stall-callback` injects
//! a 10 ms stall every 32 callbacks; `--buffer=N` chooses a supported frame size.
//! With no argument it auto-locates the built debug DLL for the host arch.
//!
//! It loads the DLL directly via `DllGetClassObject` (no registry needed),
//! creates the driver, drives init → createBuffers → start → (run ~1s) → stop →
//! disposeBuffers → release, and asserts the callback cadence and a monotonic
//! sample position.

#![cfg(windows)]
#![allow(non_snake_case)]
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

use core::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::Instant;

use marquee_asio_shared::{
    volume::VOLUME_SHARE_NAME, VolumeShare, CLSID_DATA1, CLSID_DATA2, CLSID_DATA3, CLSID_DATA4,
};
use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::FreeLibrary;
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

const DRIVER_CLSID: GUID = GUID {
    data1: CLSID_DATA1,
    data2: CLSID_DATA2,
    data3: CLSID_DATA3,
    data4: CLSID_DATA4,
};
const IID_ICLASSFACTORY: GUID = GUID {
    data1: 1,
    data2: 0,
    data3: 0,
    data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
};

// ---- ABI mirror (independent of the driver crate) ----

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AsioSamples {
    hi: u32,
    lo: u32,
}
impl AsioSamples {
    fn to_u64(self) -> u64 {
        ((self.hi as u64) << 32) | self.lo as u64
    }
}

#[repr(C)]
struct AsioBufferInfo {
    is_input: i32,
    channel_num: i32,
    buffers: [*mut c_void; 2],
}

// Host callbacks: cdecl on x86, system on x64 (must match the driver).
#[cfg(target_arch = "x86")]
type BufferSwitchFn = unsafe extern "C" fn(i32, i32);
#[cfg(not(target_arch = "x86"))]
type BufferSwitchFn = unsafe extern "system" fn(i32, i32);
#[cfg(target_arch = "x86")]
type SampleRateChangeFn = unsafe extern "C" fn(f64);
#[cfg(not(target_arch = "x86"))]
type SampleRateChangeFn = unsafe extern "system" fn(f64);
#[cfg(target_arch = "x86")]
type AsioMessageFn = unsafe extern "C" fn(i32, i32, *mut c_void, *mut f64) -> i32;
#[cfg(not(target_arch = "x86"))]
type AsioMessageFn = unsafe extern "system" fn(i32, i32, *mut c_void, *mut f64) -> i32;
// `params` is an ASIOTime the driver owns for the duration of the call; we only
// pass it through, so an opaque pointer is enough here.
#[cfg(target_arch = "x86")]
type BufferSwitchTimeInfoFn = unsafe extern "C" fn(*mut c_void, i32, i32) -> *mut c_void;
#[cfg(not(target_arch = "x86"))]
type BufferSwitchTimeInfoFn = unsafe extern "system" fn(*mut c_void, i32, i32) -> *mut c_void;

#[repr(C)]
struct AsioCallbacks {
    buffer_switch: Option<BufferSwitchFn>,
    sample_rate_did_change: Option<SampleRateChangeFn>,
    asio_message: Option<AsioMessageFn>,
    buffer_switch_time_info: Option<BufferSwitchTimeInfoFn>,
}

// IASIO methods: thiscall on x86, system on x64 — but the inherited IUnknown
// trio is STDMETHODCALLTYPE (__stdcall on x86), so it gets its own convention.
// `this` typed as *mut c_void (pointer-compatible with *mut AsioObject).
macro_rules! define_host_vtable {
    ($com:literal, $abi:literal) => {
        #[repr(C)]
        struct IAsioVtbl {
            query_interface:
                unsafe extern $com fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
            add_ref: unsafe extern $com fn(*mut c_void) -> u32,
            release: unsafe extern $com fn(*mut c_void) -> u32,
            init: unsafe extern $abi fn(*mut c_void, *mut c_void) -> i32,
            get_driver_name: unsafe extern $abi fn(*mut c_void, *mut u8),
            get_driver_version: unsafe extern $abi fn(*mut c_void) -> i32,
            get_error_message: unsafe extern $abi fn(*mut c_void, *mut u8),
            start: unsafe extern $abi fn(*mut c_void) -> i32,
            stop: unsafe extern $abi fn(*mut c_void) -> i32,
            get_channels: unsafe extern $abi fn(*mut c_void, *mut i32, *mut i32) -> i32,
            get_latencies: unsafe extern $abi fn(*mut c_void, *mut i32, *mut i32) -> i32,
            get_buffer_size:
                unsafe extern $abi fn(*mut c_void, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
            can_sample_rate: unsafe extern $abi fn(*mut c_void, f64) -> i32,
            get_sample_rate: unsafe extern $abi fn(*mut c_void, *mut f64) -> i32,
            set_sample_rate: unsafe extern $abi fn(*mut c_void, f64) -> i32,
            get_clock_sources: unsafe extern $abi fn(*mut c_void, *mut c_void, *mut i32) -> i32,
            set_clock_source: unsafe extern $abi fn(*mut c_void, i32) -> i32,
            get_sample_position:
                unsafe extern $abi fn(*mut c_void, *mut AsioSamples, *mut AsioSamples) -> i32,
            get_channel_info: unsafe extern $abi fn(*mut c_void, *mut c_void) -> i32,
            create_buffers: unsafe extern $abi fn(
                *mut c_void,
                *mut AsioBufferInfo,
                i32,
                i32,
                *mut AsioCallbacks,
            ) -> i32,
            dispose_buffers: unsafe extern $abi fn(*mut c_void) -> i32,
            control_panel: unsafe extern $abi fn(*mut c_void) -> i32,
            future: unsafe extern $abi fn(*mut c_void, i32, *mut c_void) -> i32,
            output_ready: unsafe extern $abi fn(*mut c_void) -> i32,
        }
    };
}
#[cfg(target_arch = "x86")]
define_host_vtable!("stdcall", "thiscall");
#[cfg(not(target_arch = "x86"))]
define_host_vtable!("system", "system");

#[repr(C)]
struct IClassFactoryVtbl {
    query_interface: unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    create_instance:
        unsafe extern "system" fn(*mut c_void, *mut c_void, *const GUID, *mut *mut c_void) -> i32,
    lock_server: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

type DllGetClassObjectFn =
    unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> i32;

// ---- Host callback state ----

static SWITCH_COUNT: AtomicU32 = AtomicU32::new(0);
static LAST_INDEX: AtomicI32 = AtomicI32::new(-1);
static STALL_CALLBACK: AtomicU32 = AtomicU32::new(0);
fn callback_work(count: u32) {
    if STALL_CALLBACK.load(Ordering::Relaxed) != 0 && count % 32 == 0 {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[cfg(target_arch = "x86")]
unsafe extern "C" fn on_buffer_switch(index: i32, _direct: i32) {
    let count = SWITCH_COUNT.fetch_add(1, Ordering::AcqRel);
    callback_work(count);
    LAST_INDEX.store(index, Ordering::Release);
}
#[cfg(not(target_arch = "x86"))]
unsafe extern "system" fn on_buffer_switch(index: i32, _direct: i32) {
    let count = SWITCH_COUNT.fetch_add(1, Ordering::AcqRel);
    callback_work(count);
    LAST_INDEX.store(index, Ordering::Release);
}

// Counted separately from `on_buffer_switch` so a run can tell which of the two
// callbacks the driver actually drives.
static TIME_INFO_COUNT: AtomicU32 = AtomicU32::new(0);

#[cfg(target_arch = "x86")]
unsafe extern "C" fn on_buffer_switch_time_info(
    params: *mut c_void,
    index: i32,
    _direct: i32,
) -> *mut c_void {
    on_time_info(params, index)
}
#[cfg(not(target_arch = "x86"))]
unsafe extern "system" fn on_buffer_switch_time_info(
    params: *mut c_void,
    index: i32,
    _direct: i32,
) -> *mut c_void {
    on_time_info(params, index)
}

fn on_time_info(params: *mut c_void, index: i32) -> *mut c_void {
    let count = SWITCH_COUNT.fetch_add(1, Ordering::AcqRel);
    callback_work(count);
    TIME_INFO_COUNT.fetch_add(1, Ordering::AcqRel);
    LAST_INDEX.store(index, Ordering::Release);
    params
}

#[cfg(target_arch = "x86")]
unsafe extern "C" fn on_sample_rate_did_change(_r: f64) {}
#[cfg(not(target_arch = "x86"))]
unsafe extern "system" fn on_sample_rate_did_change(_r: f64) {}

#[cfg(target_arch = "x86")]
unsafe extern "C" fn on_asio_message(selector: i32, _v: i32, _m: *mut c_void, _o: *mut f64) -> i32 {
    asio_message_reply(selector)
}
#[cfg(not(target_arch = "x86"))]
unsafe extern "system" fn on_asio_message(
    selector: i32,
    _v: i32,
    _m: *mut c_void,
    _o: *mut f64,
) -> i32 {
    asio_message_reply(selector)
}

fn asio_message_reply(selector: i32) -> i32 {
    match selector {
        1 => 1, // kAsioSelectorSupported: yes for the basics
        2 => 2, // kAsioEngineVersion: ASIO 2
        // kAsioSupportsTimeInfo. bm2dx answers 1 here, which makes a downstream
        // driver call bufferSwitchTimeInfo *instead of* bufferSwitch — so we
        // answer the same, otherwise this harness never exercises that path.
        7 => 1,
        _ => 0,
    }
}

fn locate_default_dll() -> String {
    // asio-test-host.exe lives in target/<triple>/debug; the driver DLL sits
    // right next to it after `cargo build -p marquee-asio`.
    let dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_default();
    dir.join("marquee_asio.dll").to_string_lossy().into_owned()
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn main() {
    std::process::exit(run());
}

fn run() -> i32 {
    let dll_path = std::env::args().nth(1).unwrap_or_else(locate_default_dll);
    let run_secs: u64 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);
    STALL_CALLBACK.store(
        std::env::args().any(|a| a == "--stall-callback") as u32,
        Ordering::Release,
    );
    println!(
        "[host] callback stress: {}",
        STALL_CALLBACK.load(Ordering::Relaxed) != 0
    );
    println!("[host] loading driver: {dll_path} (run {run_secs}s)");

    // Stand in for a host app and publish the live-volume block before the
    // driver loads, so a run also covers that handoff. Held for the whole run:
    // the section dies with its last handle, and the driver only opens it at
    // createBuffers. Half gain, so the driver takes its scaling path rather than
    // the unity short-circuit. Whether we created the block or joined a real
    // app's doesn't matter here — the harness always asserts its own levels.
    let volume = if std::env::args().any(|a| a == "--volume-sweep") {
        VolumeShare::create_or_open().map(|(v, _created)| v)
    } else {
        None
    };
    match &volume {
        Some(v) => {
            v.set_output_gain(0.5);
            v.set_loopback_gain(0.5);
            println!("[host] published {VOLUME_SHARE_NAME} at 50% / 50%");
        }
        None => println!("[host] live-volume sweep disabled"),
    }

    // SAFETY: Dev test harness driving the C-ABI ASIO vtable from `dll_path`:
    // all out-pointers (`factory`, `asio`, `infos`, `pos*`, `ts*`, `namebuf`)
    // are stack locals that outlive each call, and `hmod` stays loaded until
    // after `asio` is released.
    unsafe {
        let hmod = LoadLibraryW(wide(&dll_path).as_ptr());
        if hmod.is_null() {
            eprintln!("[host] FAIL: LoadLibraryW returned null (is the path right?)");
            return 2;
        }

        let Some(proc) = GetProcAddress(hmod, b"DllGetClassObject\0".as_ptr()) else {
            eprintln!("[host] FAIL: DllGetClassObject not exported");
            FreeLibrary(hmod);
            return 2;
        };
        let get_class_object: DllGetClassObjectFn = std::mem::transmute(proc);

        // 1. Get the class factory.
        let mut factory: *mut c_void = core::ptr::null_mut();
        let hr = get_class_object(&DRIVER_CLSID, &IID_ICLASSFACTORY, &mut factory);
        if hr != 0 || factory.is_null() {
            eprintln!("[host] FAIL: DllGetClassObject hr=0x{hr:08X}");
            FreeLibrary(hmod);
            return 2;
        }
        println!("[host] got class factory");

        // 2. CreateInstance → the IASIO object (hosts pass the driver CLSID as IID).
        let fvt = *(factory as *const *const IClassFactoryVtbl);
        let mut asio: *mut c_void = core::ptr::null_mut();
        let hr = ((*fvt).create_instance)(factory, core::ptr::null_mut(), &DRIVER_CLSID, &mut asio);
        if hr != 0 || asio.is_null() {
            eprintln!("[host] FAIL: CreateInstance hr=0x{hr:08X}");
            FreeLibrary(hmod);
            return 2;
        }
        println!("[host] created IASIO object");

        let vt = *(asio as *const *const IAsioVtbl);
        let mut failures = 0;

        // 3. init
        if ((*vt).init)(asio, core::ptr::null_mut()) != 1 {
            eprintln!("[host] FAIL: init returned false");
            ((*vt).release)(asio);
            FreeLibrary(hmod);
            return 1;
        }

        // driver name
        let mut namebuf = [0u8; 32];
        ((*vt).get_driver_name)(asio, namebuf.as_mut_ptr());
        let name = cstr(&namebuf);
        println!("[host] driver name: {name:?}");
        check(
            &mut failures,
            name == "Marquee ASIO",
            "driver name mismatch",
        );

        // channels
        let (mut ci, mut co) = (0i32, 0i32);
        ((*vt).get_channels)(asio, &mut ci, &mut co);
        println!("[host] channels: {ci} in / {co} out");
        // The silent fallback clock reports 0/2; the normal ASIO route forwards
        // the downstream's counts (>= 2 outputs), so accept either.
        check(
            &mut failures,
            ci >= 0 && co >= 2,
            "expected >= 2 output channels",
        );

        // buffer size
        let (mut mn, mut mx, mut pref, mut gran) = (0i32, 0i32, 0i32, 0i32);
        ((*vt).get_buffer_size)(asio, &mut mn, &mut mx, &mut pref, &mut gran);
        println!("[host] buffer size: min={mn} max={mx} pref={pref} gran={gran}");
        check(
            &mut failures,
            pref > 0 && pref >= mn && pref <= mx,
            "preferred size out of range",
        );

        // sample rate probing
        check(
            &mut failures,
            ((*vt).can_sample_rate)(asio, 48000.0) == 0
                || ((*vt).can_sample_rate)(asio, 44100.0) == 0,
            "neither 44.1k nor 48k is available",
        );
        check(
            &mut failures,
            ((*vt).can_sample_rate)(asio, 12345.0) != 0,
            "12345 should be rejected",
        );
        let mut sr = 0.0f64;
        ((*vt).get_sample_rate)(asio, &mut sr);
        println!("[host] sample rate: {sr}");

        if let Some(frames) = std::env::args().find_map(|a| {
            a.strip_prefix("--buffer=")
                .and_then(|v| v.parse::<i32>().ok())
        }) {
            if frames < mn || frames > mx || (gran > 0 && (frames - mn) % gran != 0) {
                eprintln!("[host] unsupported requested buffer: {frames}");
                ((*vt).release)(asio);
                FreeLibrary(hmod);
                return 1;
            }
            pref = frames;
        }
        println!("[host] requested frames: {pref}");
        // 4. createBuffers (2 output channels at the preferred size)
        let mut infos = [
            AsioBufferInfo {
                is_input: 0,
                channel_num: 0,
                buffers: [core::ptr::null_mut(); 2],
            },
            AsioBufferInfo {
                is_input: 0,
                channel_num: 1,
                buffers: [core::ptr::null_mut(); 2],
            },
        ];
        let mut callbacks = AsioCallbacks {
            buffer_switch: Some(on_buffer_switch),
            sample_rate_did_change: Some(on_sample_rate_did_change),
            asio_message: Some(on_asio_message),
            // Supplied like the real host does. Nulling this slot on the way to
            // a downstream driver is what crashed the loopback route.
            buffer_switch_time_info: Some(on_buffer_switch_time_info),
        };
        let hr = ((*vt).create_buffers)(asio, infos.as_mut_ptr(), 2, pref, &mut callbacks);
        check(&mut failures, hr == 0, "createBuffers failed");
        check(
            &mut failures,
            !infos[0].buffers[0].is_null() && !infos[1].buffers[1].is_null(),
            "createBuffers did not fill buffer pointers",
        );

        // 5. start, run ~1s, watch the callback cadence + sample position
        SWITCH_COUNT.store(0, Ordering::Release);
        let mut pos0 = AsioSamples::default();
        let mut ts0 = AsioSamples::default();
        ((*vt).get_sample_position)(asio, &mut pos0, &mut ts0);

        let hr = ((*vt).start)(asio);
        check(&mut failures, hr == 0, "start failed");

        // Soak length. Worth raising: the two crashes this driver has had were
        // both retained-pointer bugs on the downstream's realtime thread that
        // took ~11 s to surface, which a one-second run sails straight past.
        let run = std::time::Duration::from_secs(run_secs);
        let t0 = Instant::now();
        // Sweep the gain throughout, the way dragging a slider does, so the run
        // covers the driver's realtime thread reading the shared block while
        // this thread writes it — including the unity short-circuit switching on
        // and off mid-stream.
        let mut sweeps = 0u32;
        while t0.elapsed() < run {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if let Some(v) = &volume {
                // Sweeps the whole range, not just attenuation: above unity the
                // driver has to clip rather than wrap, and it crosses unity twice
                // per cycle so the zero-copy short-circuit toggles under load.
                let phase = (t0.elapsed().as_millis() % 2000) as f32 / 2000.0;
                v.set_output_gain(phase * marquee_asio_shared::volume::MAX_GAIN);
                v.set_loopback_gain((1.0 - phase) * marquee_asio_shared::volume::MAX_GAIN);
                sweeps += 1;
            }
        }
        let elapsed = t0.elapsed().as_secs_f64();
        println!("[host] swept the volume block {sweeps} times during the run");

        let switches = SWITCH_COUNT.load(Ordering::Acquire);
        let time_info = TIME_INFO_COUNT.load(Ordering::Acquire);
        let expected = (sr / pref as f64) * elapsed;
        println!(
            "[host] bufferSwitch fired {switches} times in {elapsed:.3}s (expected ~{expected:.0}) \
             [{time_info} via bufferSwitchTimeInfo]"
        );
        // Generous ±35% window: the fallback clock is a sleeping timer, and even
        // a hardware-clocked downstream needs slack for scheduling jitter.
        let lo = (expected * 0.65) as u32;
        let hi = (expected * 1.35) as u32 + 2;
        check(
            &mut failures,
            switches >= lo && switches <= hi,
            "bufferSwitch cadence off",
        );
        check(
            &mut failures,
            LAST_INDEX.load(Ordering::Acquire) <= 1,
            "buffer index out of 0/1",
        );

        let mut pos1 = AsioSamples::default();
        let mut ts1 = AsioSamples::default();
        ((*vt).get_sample_position)(asio, &mut pos1, &mut ts1);
        println!(
            "[host] sample position advanced {} → {}",
            pos0.to_u64(),
            pos1.to_u64()
        );
        check(
            &mut failures,
            pos1.to_u64() > pos0.to_u64(),
            "sample position did not advance",
        );
        check(
            &mut failures,
            ts1.to_u64() >= ts0.to_u64(),
            "timestamp went backwards",
        );

        // 6. teardown. Traced step by step: a crash in here is the failure mode
        // this driver has hit repeatedly, and the trace says which call died.
        eprintln!("[host] teardown: stop");
        check(&mut failures, ((*vt).stop)(asio) == 0, "stop failed");
        let switches_after_stop = SWITCH_COUNT.load(Ordering::Acquire);
        std::thread::sleep(std::time::Duration::from_millis(200));
        check(
            &mut failures,
            SWITCH_COUNT.load(Ordering::Acquire) == switches_after_stop,
            "bufferSwitch still firing after stop",
        );
        if std::env::args().any(|a| a == "--restart") {
            check(&mut failures, ((*vt).start)(asio) == 0, "restart failed");
            std::thread::sleep(std::time::Duration::from_millis(300));
            check(
                &mut failures,
                SWITCH_COUNT.load(Ordering::Acquire) > switches_after_stop,
                "callbacks did not resume",
            );
            check(
                &mut failures,
                ((*vt).stop)(asio) == 0,
                "stop after restart failed",
            );
        }
        eprintln!("[host] teardown: disposeBuffers");
        check(
            &mut failures,
            ((*vt).dispose_buffers)(asio) == 0,
            "disposeBuffers failed",
        );

        eprintln!("[host] teardown: release");
        let rc = ((*vt).release)(asio);
        println!("[host] released, refcount now {rc}");

        eprintln!("[host] teardown: FreeLibrary");
        FreeLibrary(hmod);
        eprintln!("[host] teardown: done");

        if failures == 0 {
            println!("[host] PASS: all protocol checks passed");
            0
        } else {
            eprintln!("[host] FAIL: {failures} check(s) failed");
            1
        }
    }
}

fn check(failures: &mut i32, cond: bool, msg: &str) {
    if !cond {
        eprintln!("[host]   ✗ {msg}");
        *failures += 1;
    }
}

fn cstr(buf: &[u8]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}
