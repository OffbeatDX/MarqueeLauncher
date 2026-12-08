//! "Start with Windows" via the HKCU Run key. No admin, no COM. The registry
//! is the single source of truth — nothing is mirrored into settings.json, so
//! toggling it in Task Manager can't diverge from what we show.
//!
//! The value name is a parameter because two apps use this: the launcher and
//! the tray app start independently and must not overwrite each other's entry.

/// Run-key value name for Marquee Launcher.
pub const LAUNCHER_VALUE: &str = "MarqueeLauncher";

/// Run-key value name for the Marquee ASIO tray app.
pub const TRAY_VALUE: &str = "MarqueeAsioTray";

#[cfg(windows)]
mod imp {
    use marquee_asio_shared::wide;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
        HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_SZ,
    };

    const RUN_PATH: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

    pub fn is_enabled(value_name: &str) -> bool {
        // SAFETY: `path` and `name` are NUL-terminated UTF-16 buffers, `hkey`
        // and `ty`/`size` are stack locals, and `hkey` is closed before return.
        // SAFETY: `path`, `name`, and `data` are NUL-terminated UTF-16 buffers
        // that stay live for their registry calls, and `hkey` is closed before returning.
        unsafe {
            let mut hkey: HKEY = std::ptr::null_mut();
            let path = wide(RUN_PATH);
            if RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut hkey)
                != ERROR_SUCCESS
            {
                return false;
            }
            let name = wide(value_name);
            let mut ty: u32 = 0;
            let mut size: u32 = 0;
            let res = RegQueryValueExW(
                hkey,
                name.as_ptr(),
                std::ptr::null(),
                &mut ty,
                std::ptr::null_mut(),
                &mut size,
            );
            RegCloseKey(hkey);
            res == ERROR_SUCCESS
        }
    }

    pub fn set_enabled(value_name: &str, on: bool) -> Result<(), String> {
        let exe = if on {
            Some(std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?)
        } else {
            None
        };
        // SAFETY: `path`, `name`, and `data` are NUL-terminated UTF-16 buffers
        // that stay live for their registry calls, and `hkey` is closed before returning.
        unsafe {
            let mut hkey: HKEY = std::ptr::null_mut();
            let path = wide(RUN_PATH);
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut hkey,
            ) != ERROR_SUCCESS
            {
                return Err("Can't open the Run registry key.".into());
            }
            let name = wide(value_name);
            let result = if let Some(exe) = exe {
                let quoted = format!("\"{}\"", exe.display());
                let data = wide(&quoted);
                let bytes = (data.len() * std::mem::size_of::<u16>()) as u32;
                let r = RegSetValueExW(
                    hkey,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    data.as_ptr() as *const u8,
                    bytes,
                );
                if r == ERROR_SUCCESS {
                    Ok(())
                } else {
                    Err(format!("RegSetValueExW failed ({r})"))
                }
            } else {
                let r = RegDeleteValueW(hkey, name.as_ptr());
                if r == ERROR_SUCCESS || r == ERROR_FILE_NOT_FOUND {
                    Ok(())
                } else {
                    Err(format!("RegDeleteValueW failed ({r})"))
                }
            };
            RegCloseKey(hkey);
            result
        }
    }
}

#[cfg(windows)]
pub use imp::{is_enabled, set_enabled};

#[cfg(not(windows))]
pub fn is_enabled(_value_name: &str) -> bool {
    false
}

#[cfg(not(windows))]
pub fn set_enabled(_value_name: &str, _on: bool) -> Result<(), String> {
    Err("Start with Windows is only available on Windows.".into())
}
