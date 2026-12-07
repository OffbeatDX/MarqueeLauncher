//! Clean-room reimplementation of the ASIO ABI (types, constants, callback
//! signatures) — no Steinberg SDK headers are used or vendored.
//!
//! # Calling-convention notes (the ASIO ABI warts)
//!
//! `IASIO` is *not* a normal COM interface. It is a C++ abstract class that
//! MSVC compiled with the default member-function convention, and hosts call it
//! that way:
//!
//! * On **x86**, IASIO-specific methods use `thiscall` (`this` in ECX);
//!   inherited IUnknown methods use `stdcall`. The host-supplied callbacks in
//!   [`AsioCallbacks`] use `cdecl` (`extern "C"`).
//! * On **x86_64**, there is a single calling convention, so everything is
//!   `extern "system"`.
//!
//! By contrast, the `IClassFactory` returned by `DllGetClassObject` (see
//! `com.rs`) *is* a real COM interface and uses `stdcall`/`system` on both
//! arches — that is handled separately.
//!
//! Windows is LLP64, so C `long` is 32-bit on both x86 and x64: ASIO's `long`
//! maps to `i32` everywhere.

// A deliberately complete transcription of the ABI: some constants and types
// exist for reference and are not called by the driver itself.
#![allow(non_snake_case, non_upper_case_globals, dead_code)]

use core::ffi::c_void;

/// ASIO `long`.
pub type Long = i32;
/// ASIO boolean (`ASIOBool`): 0 = false, 1 = true.
pub type AsioBool = i32;
/// ASIO error/return code (`ASIOError`).
pub type AsioError = i32;
/// ASIO sample rate (`ASIOSampleRate`) — an IEEE-754 double.
pub type AsioSampleRate = f64;

pub const ASIO_FALSE: AsioBool = 0;
pub const ASIO_TRUE: AsioBool = 1;

// ASIOError codes.
pub const ASE_OK: AsioError = 0;
pub const ASE_SUCCESS: AsioError = 0x3f48_47a0;
pub const ASE_NotPresent: AsioError = -1000;
pub const ASE_HWMalfunction: AsioError = -999;
pub const ASE_InvalidParameter: AsioError = -998;
pub const ASE_InvalidMode: AsioError = -997;
pub const ASE_SPNotAdvancing: AsioError = -996;
pub const ASE_NoClock: AsioError = -995;
pub const ASE_NoMemory: AsioError = -994;

// ASIOSampleType — we advertise 32-bit little-endian integer; the others are
// recognized when tapping a downstream driver's buffers for the loopback.
pub const ASIOSTInt16LSB: Long = 16;
pub const ASIOSTInt24LSB: Long = 17;
pub const ASIOSTInt32LSB: Long = 18;
pub const ASIOSTFloat32LSB: Long = 19;

// asioMessage selectors (host callback). Only the ones we use are named.
pub const kAsioSelectorSupported: Long = 1;
pub const kAsioEngineVersion: Long = 2;
pub const kAsioResetRequest: Long = 3;
pub const kAsioResyncRequest: Long = 5;
pub const kAsioLatenciesChanged: Long = 6;
pub const kAsioSupportsTimeInfo: Long = 7;

/// 64-bit value expressed as two 32-bit halves, matching the ASIO SDK's default
/// (non-`NATIVE_INT64`) layout for `ASIOSamples` / `ASIOTimeStamp`. `hi` is the
/// most-significant 32 bits.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AsioSamples {
    pub hi: u32,
    pub lo: u32,
}

pub type AsioTimeStamp = AsioSamples;

impl AsioSamples {
    pub fn from_u64(v: u64) -> Self {
        Self {
            hi: (v >> 32) as u32,
            lo: (v & 0xFFFF_FFFF) as u32,
        }
    }
    pub fn to_u64(self) -> u64 {
        ((self.hi as u64) << 32) | (self.lo as u64)
    }
}

/// `ASIOChannelInfo`: the host fills `channel`/`isInput`, we fill the rest.
#[repr(C)]
pub struct AsioChannelInfo {
    pub channel: Long,
    pub isInput: AsioBool,
    pub isActive: AsioBool,
    pub channelGroup: Long,
    pub sample_type: Long,
    pub name: [u8; 32],
}

/// `ASIOBufferInfo`: the host fills `isInput`/`channelNum`, we fill `buffers`.
/// Pointer size differs across arches, so this struct is 16 bytes on x86 and 24
/// on x64.
#[repr(C)]
pub struct AsioBufferInfo {
    pub isInput: AsioBool,
    pub channelNum: Long,
    pub buffers: [*mut c_void; 2],
}

/// `ASIOClockSource`.
#[repr(C)]
pub struct AsioClockSource {
    pub index: Long,
    pub associatedChannel: Long,
    pub associatedGroup: Long,
    pub isCurrentSource: AsioBool,
    pub name: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AsioTimeInfo {
    pub speed: f64,
    pub systemTime: AsioTimeStamp,
    pub samplePosition: AsioSamples,
    pub sampleRate: AsioSampleRate,
    pub flags: u32,
    pub reserved: [u8; 12],
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct AsioTimeCode {
    pub speed: f64,
    pub timeCodeSamples: AsioSamples,
    pub flags: u32,
    pub future: [u8; 64],
}

impl Default for AsioTimeCode {
    fn default() -> Self {
        Self {
            speed: 0.0,
            timeCodeSamples: AsioSamples::default(),
            flags: 0,
            future: [0; 64],
        }
    }
}

/// `ASIOTime` passed to `bufferSwitchTimeInfo`. We never read it — the loopback
/// tap only forwards the pointer between the downstream driver and the host —
/// but the layout must be right for the trampoline's signature to match.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct AsioTime {
    pub reserved: [Long; 4],
    pub timeInfo: AsioTimeInfo,
    pub timeCode: AsioTimeCode,
}

// ---- Host callback function-pointer types (cdecl on x86, system on x64). ----

#[cfg(target_arch = "x86")]
pub type BufferSwitchFn = unsafe extern "C" fn(doubleBufferIndex: Long, directProcess: AsioBool);
#[cfg(not(target_arch = "x86"))]
pub type BufferSwitchFn =
    unsafe extern "system" fn(doubleBufferIndex: Long, directProcess: AsioBool);

#[cfg(target_arch = "x86")]
pub type SampleRateDidChangeFn = unsafe extern "C" fn(sRate: AsioSampleRate);
#[cfg(not(target_arch = "x86"))]
pub type SampleRateDidChangeFn = unsafe extern "system" fn(sRate: AsioSampleRate);

#[cfg(target_arch = "x86")]
pub type AsioMessageFn =
    unsafe extern "C" fn(selector: Long, value: Long, message: *mut c_void, opt: *mut f64) -> Long;
#[cfg(not(target_arch = "x86"))]
pub type AsioMessageFn = unsafe extern "system" fn(
    selector: Long,
    value: Long,
    message: *mut c_void,
    opt: *mut f64,
) -> Long;

#[cfg(target_arch = "x86")]
pub type BufferSwitchTimeInfoFn = unsafe extern "C" fn(
    params: *mut AsioTime,
    doubleBufferIndex: Long,
    directProcess: AsioBool,
) -> *mut AsioTime;
#[cfg(not(target_arch = "x86"))]
pub type BufferSwitchTimeInfoFn = unsafe extern "system" fn(
    params: *mut AsioTime,
    doubleBufferIndex: Long,
    directProcess: AsioBool,
) -> *mut AsioTime;

/// `ASIOCallbacks` — the host hands us these at `createBuffers`. Only
/// `bufferSwitch` is required; the others may be null.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct AsioCallbacks {
    pub bufferSwitch: Option<BufferSwitchFn>,
    pub sampleRateDidChange: Option<SampleRateDidChangeFn>,
    pub asioMessage: Option<AsioMessageFn>,
    pub bufferSwitchTimeInfo: Option<BufferSwitchTimeInfoFn>,
}

// Only fn pointers, so Send + Sync on its own: it crosses to the clock thread
// without an unsafe impl. Checked here so a stateful field can't sneak in.
const _: fn() = || {
    fn shareable<T: Send + Sync>() {}
    shareable::<AsioCallbacks>();
};

/// Copy a Rust string into a fixed C `char[N]` buffer, NUL-terminated and
/// truncated to fit.
pub fn write_cstr(dst: &mut [u8], s: &str) {
    let n = dst.len();
    if n == 0 {
        return;
    }
    let bytes = s.as_bytes();
    let copy = bytes.len().min(n - 1);
    dst[..copy].copy_from_slice(&bytes[..copy]);
    dst[copy] = 0;
    for b in &mut dst[copy + 1..] {
        *b = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_roundtrip() {
        let v = 0x1234_5678_9ABC_DEF0u64;
        let s = AsioSamples::from_u64(v);
        assert_eq!(s.hi, 0x1234_5678);
        assert_eq!(s.lo, 0x9ABC_DEF0);
        assert_eq!(s.to_u64(), v);
    }

    #[test]
    fn write_cstr_truncates_and_terminates() {
        let mut buf = [0xAAu8; 8];
        write_cstr(&mut buf, "Marquee ASIO");
        assert_eq!(&buf[..7], b"Marquee");
        assert_eq!(buf[7], 0);
    }

    #[test]
    fn write_cstr_short_string_zero_fills() {
        let mut buf = [0xAAu8; 6];
        write_cstr(&mut buf, "L");
        assert_eq!(&buf, b"L\0\0\0\0\0");
    }

    #[test]
    fn callbacks_is_four_pointers() {
        // The downstream driver reads this struct directly (and retains the
        // pointer), so its layout must match C `ASIOCallbacks` exactly: four
        // function pointers, `Option<fn>` niche-optimized to a nullable pointer.
        assert_eq!(
            core::mem::size_of::<AsioCallbacks>(),
            4 * core::mem::size_of::<*const c_void>()
        );
        assert_eq!(
            core::mem::size_of::<Option<BufferSwitchFn>>(),
            core::mem::size_of::<*const c_void>()
        );
    }

    #[test]
    fn buffer_info_pointer_sized() {
        // isInput(4) + channelNum(4) + 2 pointers.
        let expected = 8 + 2 * core::mem::size_of::<*mut c_void>();
        assert_eq!(core::mem::size_of::<AsioBufferInfo>(), expected);
    }
}
