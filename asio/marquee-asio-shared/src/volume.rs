//! Live volume control shared between the launcher and the driver.
//!
//! The other launcher → driver channel, `asio.json`, is read once at `init()`.
//! That is fine for settings chosen before launch, but a slider has to reach a
//! driver already running inside the game process, so this uses a small named
//! shared-memory block instead: the launcher writes, the driver's realtime tap
//! reads one relaxed atomic per callback.
//!
//! # Why gains live here and not in the audio API
//!
//! ASIO deliberately bypasses the Windows mixer, so an ASIO stream has no OS
//! volume to set — the only way to change its level is to scale the samples. The
//! driver does that in its buffer-switch tap (see `asio_out.rs`).
//!
//! # Two writers
//!
//! More than one app can front the driver — the launcher and the tray app — and
//! either may start first, so neither can assume it is the one that created the
//! block. [`VolumeShare::create_or_open`] reports which it did, and only the
//! creator seeds the gains: a second app stamping its own startup values would
//! reset a fader the user is listening to. Both then write freely, and both
//! converge because a settings change on either side pushes new gains here.
//! The driver only ever reads.
//!
//! # Integrity levels
//!
//! Games can launch elevated while the host app is not. A higher-integrity
//! process may read a lower-integrity object, so that direction is fine by
//! default. The reverse — an *elevated* host app plus a non-elevated game —
//! would be blocked by the default DACL, so [`VolumeShare::create_or_open`]
//! grants Everyone explicitly. If the mapping can't be opened at all the driver
//! falls back to the gains in `asio.json`, so a failure here costs live
//! updates, not audio.

/// Name of the shared mapping. Session-local: the launcher and the game it
/// started are always in the same session. Versioned so a layout change can
/// never be read by a mismatched peer.
pub const VOLUME_SHARE_NAME: &str = "Local\\MarqueeAsioVolume.v1";

/// Identifies a correctly initialized block ("MQVL").
#[cfg(windows)]
const MAGIC: u32 = 0x4D51_564C;

/// Gain range. Above [`UNITY_GAIN`] this is a boost, which *can* drive samples
/// past full scale — the driver's scaling pass clamps for exactly that reason
/// (see `asio_out::scale_in_place`). Games like IIDX master fairly quietly, so
/// the headroom is useful even though loud material will clip if pushed.
pub const MIN_GAIN: f32 = 0.0;
pub const UNITY_GAIN: f32 = 1.0;
pub const MAX_GAIN: f32 = 2.0;

/// Highest percentage the UI offers. 100% is unity, not the maximum.
pub const MAX_PERCENT: u32 = 200;

/// Clamp an arbitrary gain into the usable range. NaN maps to **unity**, not the
/// maximum: a corrupt value should fall back to "unchanged", never to full boost.
pub fn clamp_gain(g: f32) -> f32 {
    if g.is_nan() {
        return UNITY_GAIN;
    }
    g.clamp(MIN_GAIN, MAX_GAIN)
}

/// Convert a 0..=200 percentage from the UI into a linear gain (100% = unity).
pub fn percent_to_gain(percent: u32) -> f32 {
    clamp_gain(percent.min(MAX_PERCENT) as f32 / 100.0)
}

/// Convert a linear gain back to the nearest 0..=200 percentage.
pub fn gain_to_percent(gain: f32) -> u32 {
    (clamp_gain(gain) * 100.0).round() as u32
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    use windows_sys::Win32::Foundation::{
        CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS,
        ERROR_FILE_NOT_FOUND, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        SDDL_REVISION_1,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_READ,
        FILE_MAP_WRITE, PAGE_READWRITE,
    };
    use windows_sys::Win32::System::Threading::{
        CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken, ReleaseMutex,
        WaitForSingleObject,
    };
    struct InitLock(HANDLE);
    impl Drop for InitLock {
        fn drop(&mut self) {
            // SAFETY: InitLock is built only from a mutex handle this thread
            // just acquired, and Drop runs once, so it is owned and held here.
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }

    /// The shared block itself. `#[repr(C)]` because two separately compiled
    /// binaries (launcher exe and driver DLL, in different processes and
    /// possibly different architectures) map the same bytes.
    #[repr(C)]
    struct VolumeBlock {
        magic: AtomicU32,
        /// Linear gains stored as `f32::to_bits`, so the realtime reader needs
        /// only a relaxed load and a bit-cast.
        output_gain: AtomicU32,
        loopback_gain: AtomicU32,
    }

    /// A mapped view of the volume block. Dropping it unmaps and closes; the
    /// kernel frees the section once every holder is gone, so the launcher
    /// keeping one open is what makes the block outlive any single game.
    pub struct VolumeShare {
        handle: HANDLE,
        view: *mut VolumeBlock,
        writable: bool,
    }

    // SAFETY: the view is only ever touched through atomics, the handle is a
    // kernel object usable from any thread, and both stay valid until Drop.
    unsafe impl Send for VolumeShare {}
    // SAFETY: as for Send; `&self` methods do nothing but atomic loads/stores.
    unsafe impl Sync for VolumeShare {}

    unsafe fn current_user_sid_string() -> Option<String> {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut needed = 0u32;
        GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        if needed < std::mem::size_of::<TOKEN_USER>() as u32 {
            CloseHandle(token);
            return None;
        }
        let mut buf = vec![0u8; needed as usize];
        let ok = GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) != 0;
        CloseHandle(token);
        if !ok {
            return None;
        }
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut pstr: *mut u16 = std::ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut pstr) == 0 || pstr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while *pstr.add(len) != 0 {
            len += 1;
        }
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(pstr, len));
        LocalFree(pstr.cast());
        Some(sid)
    }

    unsafe fn build_sd(sddl: &str) -> *mut core::ffi::c_void {
        let mut psd = std::ptr::null_mut();
        let w = crate::wide(sddl);
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            w.as_ptr(),
            SDDL_REVISION_1,
            &mut psd,
            std::ptr::null_mut(),
        ) != 0
        {
            psd
        } else {
            std::ptr::null_mut()
        }
    }

    /// Create or open a session-local mutex scoped to the current user (plus
    /// Administrators and SYSTEM) at Medium integrity level so Medium-IL and
    /// High-IL processes synchronize cleanly while Low-IL sandboxes and other
    /// users are blocked. Falls back to `OpenMutexW(0x0010_0001)` on
    /// `ERROR_ACCESS_DENIED`.
    pub fn create_user_mutex(name: &str) -> HANDLE {
        // SAFETY: `current_user_sid_string` and `build_sd` validate Win32 handles/pointers;
        // `psd` is freed immediately after `CreateMutexW`, and `wname` is NUL-terminated.
        unsafe {
            let sid = current_user_sid_string();
            let psd = sid
                .as_deref()
                .map(|s| {
                    build_sd(&format!(
                        "D:(A;;0x00100001;;;{s})(A;;0x00100001;;;BA)(A;;0x00100001;;;SY)S:(ML;;NW;;;ME)"
                    ))
                })
                .unwrap_or(std::ptr::null_mut());
            let mut sa = SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: psd,
                bInheritHandle: 0,
            };
            let psa = if psd.is_null() {
                std::ptr::null_mut()
            } else {
                &mut sa as *mut _
            };
            let wname = crate::wide(name);
            let mut h = std::ptr::null_mut();
            for _ in 0..2 {
                h = CreateMutexW(psa, 0, wname.as_ptr());
                if !h.is_null() {
                    break;
                }
                if GetLastError() != ERROR_ACCESS_DENIED {
                    break;
                }
                h = OpenMutexW(0x0010_0001, 0, wname.as_ptr());
                if !h.is_null() || GetLastError() != ERROR_FILE_NOT_FOUND {
                    break;
                }
            }
            if !psd.is_null() {
                LocalFree(psd);
            }
            h
        }
    }

    impl VolumeShare {
        /// Create the mapping, or open it if another app got there first, for
        /// writing. Each host app calls this once at startup and holds it for
        /// its lifetime — the section lives as long as any holder does, which
        /// is what makes the block outlast a single game.
        ///
        /// Returns the share and **whether this call created it**. Only the
        /// creator should seed the gains from its saved settings; a late
        /// starter doing so would overwrite whatever the running app has set.
        pub fn create_or_open() -> Option<(VolumeShare, bool)> {
            Self::create_or_open_named(VOLUME_SHARE_NAME)
        }

        /// [`Self::create_or_open`] against an explicit mapping name. The name
        /// is session-global, so tests need their own to avoid colliding with
        /// each other and with any app running on the same desktop.
        #[doc(hidden)]
        pub fn create_or_open_named(name: &str) -> Option<(VolumeShare, bool)> {
            // SAFETY: every pointer passed to Win32 here (`psd_map`, `sa_map`,
            // the wide names) is live for its call; each handle is checked
            // before use and closed on every early return. The view is the
            // size of a VolumeBlock, page-aligned, and all-atomic, so
            // dereferencing `block` is sound even while other processes write it.
            unsafe {
                // Serialize the initial stamp: two simultaneous starters must
                // not both decide that an unstamped mapping belongs to them.
                let init = create_user_mutex(&format!("{name}-init"));
                if init.is_null() {
                    return None;
                }
                let wait = WaitForSingleObject(init, 5000);
                if wait != windows_sys::Win32::Foundation::WAIT_OBJECT_0
                    && wait != windows_sys::Win32::Foundation::WAIT_ABANDONED
                {
                    CloseHandle(init);
                    return None;
                }
                let _init = InitLock(init);

                // Scope the DACL to the current user (+ Administrators/SYSTEM)
                // with only read/write (no WRITE_DAC/GA) and Medium mandatory
                // label so same-user Medium-IL and High-IL apps/games share
                // cleanly while Low-IL sandboxes and other users are blocked.
                let sid = current_user_sid_string();
                let psd_map = sid
                    .as_deref()
                    .map(|s| {
                        build_sd(&format!(
                            "D:(A;;0x00000006;;;{s})(A;;0x00000006;;;BA)(A;;0x00000006;;;SY)S:(ML;;NW;;;ME)"
                        ))
                    })
                    .unwrap_or(std::ptr::null_mut());

                let mut sa_map = SECURITY_ATTRIBUTES {
                    nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                    lpSecurityDescriptor: psd_map,
                    bInheritHandle: 0,
                };
                let psa_map = if psd_map.is_null() {
                    std::ptr::null_mut()
                } else {
                    &mut sa_map as *mut _
                };
                let wname = crate::wide(name);
                let mut handle = std::ptr::null_mut();
                let mut existed = false;
                for _ in 0..2 {
                    handle = CreateFileMappingW(
                        INVALID_HANDLE_VALUE,
                        psa_map,
                        PAGE_READWRITE,
                        0,
                        std::mem::size_of::<VolumeBlock>() as u32,
                        wname.as_ptr(),
                    );
                    // Must be read straight after the call: this is the only way to
                    // tell "created it" from "opened someone else's", and any
                    // intervening call would clobber it.
                    let err = GetLastError();
                    if !handle.is_null() {
                        existed = err == ERROR_ALREADY_EXISTS;
                        break;
                    }
                    if err != ERROR_ACCESS_DENIED {
                        break;
                    }
                    // The DACL grants only read/write (0x00000006, no WRITE_DAC/GA),
                    // so CreateFileMappingW on an existing section is denied when it
                    // requests SECTION_ALL_ACCESS; open it with the granted mask.
                    handle = OpenFileMappingW(FILE_MAP_WRITE | FILE_MAP_READ, 0, wname.as_ptr());
                    if !handle.is_null() {
                        existed = true;
                        break;
                    }
                    if GetLastError() != ERROR_FILE_NOT_FOUND {
                        break;
                    }
                }
                if !psd_map.is_null() {
                    LocalFree(psd_map);
                }
                if handle.is_null() {
                    return None;
                }

                let view = MapViewOfFile(
                    handle,
                    FILE_MAP_WRITE,
                    0,
                    0,
                    std::mem::size_of::<VolumeBlock>(),
                );
                if view.Value.is_null() {
                    CloseHandle(handle);
                    return None;
                }
                let block = view.Value as *mut VolumeBlock;
                // Treat an existing-but-unstamped section as ours too: a peer
                // that died between CreateFileMapping and the stamp would
                // otherwise leave the block permanently unusable.
                let created = !existed || (*block).magic.load(Ordering::Acquire) != MAGIC;
                if created {
                    // A freshly created section is zero-filled, which reads as
                    // silence. Stamp unity so a caller that fails to seed is
                    // merely un-adjusted rather than mute — the real levels
                    // arrive immediately after from the caller's settings.
                    (*block)
                        .output_gain
                        .store(UNITY_GAIN.to_bits(), Ordering::Relaxed);
                    (*block)
                        .loopback_gain
                        .store(UNITY_GAIN.to_bits(), Ordering::Relaxed);
                    (*block).magic.store(MAGIC, Ordering::Release);
                }
                Some((
                    VolumeShare {
                        handle,
                        view: block,
                        writable: true,
                    },
                    created,
                ))
            }
        }

        /// Open an existing mapping read-only. The driver calls this at `init()`;
        /// `None` means no host app is running and the caller should fall back
        /// to the gains from `asio.json`.
        pub fn open() -> Option<VolumeShare> {
            Self::open_named(VOLUME_SHARE_NAME)
        }

        /// [`Self::open`] against an explicit mapping name; see
        /// [`Self::create_or_open_named`].
        #[doc(hidden)]
        pub fn open_named(name: &str) -> Option<VolumeShare> {
            // SAFETY: as in create_or_open_named. Every creator sizes the
            // section as a VolumeBlock, and the view is only read through
            // atomics (it is mapped read-only; the setters check `writable`).
            unsafe {
                let handle = OpenFileMappingW(FILE_MAP_READ, 0, crate::wide(name).as_ptr());
                if handle.is_null() {
                    return None;
                }
                let view = MapViewOfFile(
                    handle,
                    FILE_MAP_READ,
                    0,
                    0,
                    std::mem::size_of::<VolumeBlock>(),
                );
                if view.Value.is_null() {
                    CloseHandle(handle);
                    return None;
                }
                let block = view.Value as *mut VolumeBlock;
                if (*block).magic.load(Ordering::Acquire) != MAGIC {
                    // Mapped, but never initialized by a launcher — unusable.
                    UnmapViewOfFile(view);
                    CloseHandle(handle);
                    return None;
                }
                Some(VolumeShare {
                    handle,
                    view: block,
                    writable: false,
                })
            }
        }

        /// Current output gain. Safe to call from a realtime thread: one relaxed
        /// atomic load, no locking or allocation.
        pub fn output_gain(&self) -> f32 {
            // SAFETY: `view` is a live mapping of a VolumeBlock until Drop.
            clamp_gain(f32::from_bits(unsafe {
                (*self.view).output_gain.load(Ordering::Relaxed)
            }))
        }

        /// Current loopback gain. Realtime-safe, as [`Self::output_gain`].
        pub fn loopback_gain(&self) -> f32 {
            // SAFETY: `view` is a live mapping of a VolumeBlock until Drop.
            clamp_gain(f32::from_bits(unsafe {
                (*self.view).loopback_gain.load(Ordering::Relaxed)
            }))
        }

        pub fn set_output_gain(&self, gain: f32) {
            if self.writable {
                // SAFETY: live mapping until Drop, and `writable` means it was
                // mapped with FILE_MAP_WRITE, so the store can't fault.
                unsafe {
                    (*self.view)
                        .output_gain
                        .store(clamp_gain(gain).to_bits(), Ordering::Relaxed);
                }
            }
        }

        pub fn set_loopback_gain(&self, gain: f32) {
            if self.writable {
                // SAFETY: live mapping until Drop, and `writable` means it was
                // mapped with FILE_MAP_WRITE, so the store can't fault.
                unsafe {
                    (*self.view)
                        .loopback_gain
                        .store(clamp_gain(gain).to_bits(), Ordering::Relaxed);
                }
            }
        }
    }

    impl Drop for VolumeShare {
        fn drop(&mut self) {
            // SAFETY: `view` and `handle` came from MapViewOfFile and
            // CreateFileMapping/OpenFileMapping, and are released only here.
            unsafe {
                UnmapViewOfFile(
                    windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                        Value: self.view as *mut core::ffi::c_void,
                    },
                );
                CloseHandle(self.handle);
            }
        }
    }
}

/// Non-Windows stub so the crate still builds and tests off-platform. There is
/// no driver to talk to there, so every operation is a no-op at unity gain.
#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct VolumeShare;

    impl VolumeShare {
        pub fn create_or_open() -> Option<(VolumeShare, bool)> {
            None
        }
        #[doc(hidden)]
        pub fn create_or_open_named(_name: &str) -> Option<(VolumeShare, bool)> {
            None
        }
        pub fn open() -> Option<VolumeShare> {
            None
        }
        #[doc(hidden)]
        pub fn open_named(_name: &str) -> Option<VolumeShare> {
            None
        }
        // Unity, not the maximum: an unreachable block must read as "leave the
        // audio alone", never as full boost.
        pub fn output_gain(&self) -> f32 {
            UNITY_GAIN
        }
        pub fn loopback_gain(&self) -> f32 {
            UNITY_GAIN
        }
        pub fn set_output_gain(&self, _gain: f32) {}
        pub fn set_loopback_gain(&self, _gain: f32) {}
    }
}

#[cfg(windows)]
pub use imp::create_user_mutex;
pub use imp::VolumeShare;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_round_trips() {
        for p in [0u32, 1, 37, 50, 99, 100, 137, 200] {
            assert_eq!(gain_to_percent(percent_to_gain(p)), p);
        }
    }

    #[test]
    fn hundred_percent_is_exactly_unity() {
        // Exact, not approximate: the driver short-circuits its whole scaling
        // pass on `gain == UNITY_GAIN`, keeping the passthrough zero-copy.
        assert_eq!(percent_to_gain(100), UNITY_GAIN);
    }

    #[test]
    fn gains_clamp_to_range() {
        assert_eq!(clamp_gain(5.0), MAX_GAIN);
        assert_eq!(clamp_gain(-1.0), MIN_GAIN);
        // NaN would slip past a bare `clamp`. It must land on unity — falling
        // back to full boost would be a nasty surprise.
        assert_eq!(clamp_gain(f32::NAN), UNITY_GAIN);
        // Percentages beyond the UI maximum saturate.
        assert_eq!(percent_to_gain(500), MAX_GAIN);
        assert_eq!(gain_to_percent(MAX_GAIN), MAX_PERCENT);
    }

    /// A mapping name unique to this test, so the session-global block one test
    /// creates can't be seen by another — or by a launcher running on the same
    /// desktop while the suite runs.
    #[cfg(windows)]
    fn test_share_name(tag: &str) -> String {
        format!("Local\\MarqueeAsioVolume.test.{}.{tag}", std::process::id())
    }

    #[cfg(windows)]
    #[test]
    fn second_creator_does_not_reset_a_live_gain() {
        // The two-app case: the tray sets a level, the launcher starts, and the
        // fader must not jump. Only the first caller is told it created the
        // block, so only it seeds.
        let name = test_share_name("second-creator");
        let Some((first, created)) = VolumeShare::create_or_open_named(&name) else {
            return; // no shared-memory access in this environment
        };
        assert!(created, "the first caller creates the block");
        first.set_output_gain(0.6);

        let (second, created_again) = VolumeShare::create_or_open_named(&name).unwrap();
        assert!(
            !created_again,
            "a later caller must not claim to have created it"
        );
        // A late starter that (wrongly) seeded would show unity here.
        assert_eq!(second.output_gain(), 0.6);
        assert_eq!(first.output_gain(), 0.6);
        // The second handle must also be writable and visible to the first.
        second.set_output_gain(0.8);
        assert_eq!(first.output_gain(), 0.8);
    }

    #[cfg(windows)]
    #[test]
    fn a_new_block_starts_at_unity() {
        // Never at full boost: an app that fails to seed must leave the audio
        // alone rather than double it.
        let name = test_share_name("fresh");
        let Some((fresh, created)) = VolumeShare::create_or_open_named(&name) else {
            return;
        };
        assert!(created);
        assert_eq!(fresh.output_gain(), UNITY_GAIN);
        assert_eq!(fresh.loopback_gain(), UNITY_GAIN);
    }

    #[cfg(windows)]
    #[test]
    fn create_then_open_sees_written_gains() {
        let name = test_share_name("create-open");
        let Some((writer, _)) = VolumeShare::create_or_open_named(&name) else {
            return; // no shared-memory access in this environment
        };
        writer.set_output_gain(0.25);
        writer.set_loopback_gain(0.5);

        let reader =
            VolumeShare::open_named(&name).expect("mapping should be open-able once created");
        assert_eq!(reader.output_gain(), 0.25);
        assert_eq!(reader.loopback_gain(), 0.5);

        // A read-only view must not be able to write back.
        reader.set_output_gain(1.0);
        assert_eq!(writer.output_gain(), 0.25);
    }
}
