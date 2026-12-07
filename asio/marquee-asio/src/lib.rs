//! **Marquee ASIO** — a virtual ASIO driver DLL loaded in-process by spice2x
//! games. It presents an `IASIO` device named "Marquee ASIO" and passes the
//! game's audio through to a user-chosen downstream hardware ASIO driver
//! through a separate hardware-owning process, with an optional mirror for OBS.
//!
//! ASIO is a trademark of Steinberg Media Technologies GmbH. This crate does not
//! include or derive from the Steinberg ASIO SDK; the ABI is reimplemented
//! clean-room in [`abi`].
//!
//! ## Build note
//! Build the driver with `--profile driver` (panic = unwind). The release
//! profile aborts on panic, which would take the *game* process down instead of
//! letting the C-ABI boundary convert the panic to an ASIO error code.

#![cfg(windows)]
// Every unsafe block says why it holds; CI denies warnings, so new ones must too.
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]
// LNK4104 asks for the COM entry points to be PRIVATE (hidden from import
// libs). Only rustc's generated .def could say so, and COM resolves them by
// name at runtime either way, so the advice has no effect on this DLL.
#![allow(linker_messages)]

mod abi;
mod asio_out;
mod broker;
mod com;
mod driver;
mod logging;
mod loopback;
mod ring;

/// Entry point for the matching, separately running hardware owner.
pub fn run_audio_host() -> i32 {
    broker::host_main()
}

use core::ffi::c_void;

use windows_sys::core::GUID;

use com::{class_factory_ptr, is_factory_iid, CLASS_E_CLASSNOTAVAILABLE};
use driver::{guid_eq, live_objects, DRIVER_CLSID, E_NOINTERFACE, S_FALSE, S_OK};

/// Standard COM export: hand back the class factory for our CLSID.
///
/// # Safety
/// Called by the COM runtime with valid `rclsid`/`riid`/`ppv` pointers.
#[no_mangle]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    if rclsid.is_null() || riid.is_null() || ppv.is_null() {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    *ppv = core::ptr::null_mut();
    if !guid_eq(&*rclsid, &DRIVER_CLSID) {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    if !is_factory_iid(&*riid) {
        return E_NOINTERFACE;
    }
    *ppv = class_factory_ptr();
    S_OK
}

/// Standard COM export: allow unload only when no objects are alive.
///
/// # Safety
/// Called by the COM runtime.
#[no_mangle]
pub unsafe extern "system" fn DllCanUnloadNow() -> i32 {
    if live_objects() == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

/// DLL entry point. Only used to disable per-thread notifications (a minor
/// perf/robustness win for an audio DLL); the real work is in the COM exports.
///
/// # Safety
/// Called by the loader.
#[no_mangle]
pub unsafe extern "system" fn DllMain(
    hinst: *mut c_void,
    reason: u32,
    _reserved: *mut c_void,
) -> i32 {
    const DLL_PROCESS_ATTACH: u32 = 1;
    if reason == DLL_PROCESS_ATTACH {
        use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
        DisableThreadLibraryCalls(hinst);
    }
    1 // TRUE
}
