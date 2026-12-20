#[cfg(target_os = "linux")]
pub use crate::platform::rotation_linux::Rotation;

/// Owned by a running game. Also restored on failed spawn and launcher exit.
#[cfg(windows)]
pub struct Rotation(i32);

#[cfg(windows)]
impl Rotation {
    pub fn begin(deg: i32) -> Result<Option<Self>, String> {
        Ok(current_rotation().map(|previous| {
            set_rotation(deg);
            Self(previous)
        }))
    }
}

#[cfg(windows)]
impl Drop for Rotation {
    fn drop(&mut self) {
        set_rotation(self.0);
    }
}

#[cfg(windows)]
pub fn current_rotation() -> Option<i32> {
    read_devmode()
        // SAFETY: Every member of DEVMODEW's unions is plain integers, so
        // reading any of them is defined; EnumDisplaySettingsW filled this one,
        // and the display variant is the one a display mode uses.
        .map(|dm| deg_from_orientation(unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation }))
}

#[cfg(windows)]
pub fn set_rotation(deg: i32) {
    use windows_sys::Win32::Graphics::Gdi::{
        ChangeDisplaySettingsExW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYORIENTATION, DM_PELSHEIGHT,
        DM_PELSWIDTH,
    };
    let Some(mut dm) = read_devmode() else { return };
    let target = orientation_from_deg(deg);
    // SAFETY: The union accesses are to plain-integer fields (any bit pattern
    // is valid). ChangeDisplaySettingsExW borrows `dm`, a complete DEVMODEW
    // filled by EnumDisplaySettingsW, for the call only; the null arguments
    // select the primary display and leave the reserved hwnd/lParam unset as
    // documented.
    unsafe {
        let cur = dm.Anonymous1.Anonymous2.dmDisplayOrientation;
        if cur == target {
            return;
        }
        if (cur % 2) != (target % 2) {
            std::mem::swap(&mut dm.dmPelsWidth, &mut dm.dmPelsHeight);
        }
        dm.Anonymous1.Anonymous2.dmDisplayOrientation = target;
        dm.dmFields |= DM_DISPLAYORIENTATION | DM_PELSWIDTH | DM_PELSHEIGHT;
        let rc = ChangeDisplaySettingsExW(
            std::ptr::null(),
            &dm,
            std::ptr::null_mut(),
            0,
            std::ptr::null(),
        );
        if rc != DISP_CHANGE_SUCCESSFUL {
            // A silent failure here leaves the panel stuck rotated after game exit.
            log::warn!("set_rotation({deg}) failed: ChangeDisplaySettingsExW returned {rc}");
        }
    }
}

#[cfg(windows)]
fn read_devmode() -> Option<windows_sys::Win32::Graphics::Gdi::DEVMODEW> {
    use windows_sys::Win32::Graphics::Gdi::{
        EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS,
    };
    // SAFETY: DEVMODEW is plain data, so all-zero is valid, and dmSize is set
    // as the API requires. The call only writes into `dm`, which outlives it; a
    // null device name means the current display.
    unsafe {
        let mut dm: DEVMODEW = std::mem::zeroed();
        dm.dmSize = std::mem::size_of::<DEVMODEW>() as u16;
        if EnumDisplaySettingsW(std::ptr::null(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
            Some(dm)
        } else {
            None
        }
    }
}

#[cfg(windows)]
fn deg_from_orientation(o: u32) -> i32 {
    match o {
        1 => 90,
        2 => 180,
        3 => 270,
        _ => 0,
    }
}
#[cfg(windows)]
fn orientation_from_deg(d: i32) -> u32 {
    match d {
        90 => 1,
        180 => 2,
        270 => 3,
        _ => 0,
    }
}
