//! COM class-object plumbing: the `IClassFactory` that `DllGetClassObject`
//! hands back so `CoCreateInstance` can build an [`AsioObject`].
//!
//! Unlike `IASIO`, `IClassFactory` *is* a real COM interface, so it uses the
//! standard convention (`stdcall` on x86, the uniform convention on x64) — which
//! is `extern "system"` on both arches. The factory is a process-wide singleton
//! with no meaningful ref count.

use core::ffi::c_void;

use windows_sys::core::GUID;

use crate::driver::{guid_eq, AsioObject, E_NOINTERFACE, IID_IUNKNOWN, S_OK};

pub const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110u32 as i32;
pub const CLASS_E_CLASSNOTAVAILABLE: i32 = 0x8004_0111u32 as i32;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
const E_FAIL: i32 = 0x8000_4005u32 as i32;

/// `IID_IClassFactory` — `{00000001-0000-0000-C000-000000000046}`.
const IID_ICLASSFACTORY: GUID = GUID {
    data1: 1,
    data2: 0,
    data3: 0,
    data4: [0xC0, 0, 0, 0, 0, 0, 0, 0x46],
};

#[repr(C)]
struct IClassFactoryVtbl {
    query_interface:
        unsafe extern "system" fn(*mut ClassFactory, *const GUID, *mut *mut c_void) -> i32,
    add_ref: unsafe extern "system" fn(*mut ClassFactory) -> u32,
    release: unsafe extern "system" fn(*mut ClassFactory) -> u32,
    create_instance: unsafe extern "system" fn(
        *mut ClassFactory,
        *mut c_void,
        *const GUID,
        *mut *mut c_void,
    ) -> i32,
    lock_server: unsafe extern "system" fn(*mut ClassFactory, i32) -> i32,
}

#[repr(C)]
pub struct ClassFactory {
    vtable: *const IClassFactoryVtbl,
}

// SAFETY: the singleton's only field points at a static, immutable vtable, and
// it is only ever read through a shared pointer.
unsafe impl Sync for ClassFactory {}

unsafe extern "system" fn factory_query_interface(
    this: *mut ClassFactory,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if riid.is_null() || ppv.is_null() {
            return E_INVALIDARG;
        }
        let iid = &*riid;
        if guid_eq(iid, &IID_ICLASSFACTORY) || guid_eq(iid, &IID_IUNKNOWN) {
            *ppv = this as *mut c_void;
            S_OK
        } else {
            *ppv = core::ptr::null_mut();
            E_NOINTERFACE
        }
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn factory_add_ref(_this: *mut ClassFactory) -> u32 {
    // Static singleton: never actually freed.
    1
}

unsafe extern "system" fn factory_release(_this: *mut ClassFactory) -> u32 {
    1
}

unsafe extern "system" fn factory_create_instance(
    _this: *mut ClassFactory,
    outer: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> i32 {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if ppv.is_null() || riid.is_null() {
            return E_INVALIDARG;
        }
        *ppv = core::ptr::null_mut();
        if !outer.is_null() {
            return CLASS_E_NOAGGREGATION; // we don't support aggregation
        }
        // Create with ref count 1; QueryInterface bumps to 2, then we release our
        // creation reference, leaving 1 held by the caller (the standard pattern).
        let obj = AsioObject::new_raw();
        let hr = AsioObject::qi(obj, riid, ppv);
        AsioObject::release(obj);
        hr
    }))
    .unwrap_or(E_FAIL)
}

unsafe extern "system" fn factory_lock_server(_this: *mut ClassFactory, _lock: i32) -> i32 {
    S_OK
}

static FACTORY_VTBL: IClassFactoryVtbl = IClassFactoryVtbl {
    query_interface: factory_query_interface,
    add_ref: factory_add_ref,
    release: factory_release,
    create_instance: factory_create_instance,
    lock_server: factory_lock_server,
};

static FACTORY: ClassFactory = ClassFactory {
    vtable: &FACTORY_VTBL,
};

/// Pointer to the process-wide class factory, for `DllGetClassObject`.
pub fn class_factory_ptr() -> *mut c_void {
    &FACTORY as *const ClassFactory as *mut c_void
}

/// Whether `riid` is one the class factory can hand back.
pub fn is_factory_iid(riid: &GUID) -> bool {
    guid_eq(riid, &IID_ICLASSFACTORY) || guid_eq(riid, &IID_IUNKNOWN)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{DRIVER_CLSID, E_NOINTERFACE};

    #[test]
    fn factory_iids_and_null_guards() {
        assert!(is_factory_iid(&IID_ICLASSFACTORY));
        assert!(is_factory_iid(&IID_IUNKNOWN));
        assert!(!is_factory_iid(&DRIVER_CLSID));

        let mut out: *mut c_void = core::ptr::null_mut();
        // SAFETY: passing valid pointers to the singleton factory.
        unsafe {
            assert_eq!(
                factory_query_interface(class_factory_ptr().cast(), core::ptr::null(), &mut out),
                E_INVALIDARG
            );
            assert_eq!(
                factory_query_interface(class_factory_ptr().cast(), &DRIVER_CLSID, &mut out),
                E_NOINTERFACE
            );
            assert_eq!(
                factory_query_interface(class_factory_ptr().cast(), &IID_ICLASSFACTORY, &mut out),
                S_OK
            );
            assert!(!out.is_null());
            assert_eq!(
                factory_create_instance(
                    class_factory_ptr().cast(),
                    1 as *mut c_void,
                    &DRIVER_CLSID,
                    &mut out
                ),
                CLASS_E_NOAGGREGATION
            );
            assert_eq!(
                factory_create_instance(
                    class_factory_ptr().cast(),
                    core::ptr::null_mut(),
                    &DRIVER_CLSID,
                    core::ptr::null_mut()
                ),
                E_INVALIDARG
            );
        }
    }
}
