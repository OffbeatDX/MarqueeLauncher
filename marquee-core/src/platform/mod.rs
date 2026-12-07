//! Platform capabilities, copy, and OS-specific helpers.
//!
//! Keeps Windows-only capabilities (Marquee ASIO, spice2x/segatools arcade
//! runners, Win32 subscreen touch routing, display rotation, WASAPI UI sounds)
//! separated from the cross-platform launcher core so Linux (and future
//! platforms) hide unsupported surfaces cleanly without scattering `cfg`
//! checks across the UI.

pub mod autostart;
pub mod instance;

use std::path::Path;

pub const HAS_ASIO: bool = cfg!(windows);
pub const HAS_ARCADE: bool = cfg!(windows);
pub const HAS_SUBSCREEN: bool = cfg!(windows);
pub const HAS_ROTATION: bool = cfg!(windows);
pub const HAS_SOUNDS: bool = cfg!(windows);

pub const AUTOSTART_LABEL: &str = if cfg!(windows) {
    "Start with Windows"
} else {
    "Start at login"
};

pub const PROGRAM_HINT: &str = if cfg!(windows) {
    ".exe, .bat, or .ps1"
} else {
    "Executable or script"
};

pub const PROGRAM_PLACEHOLDER: &str = if cfg!(windows) {
    "C:\\path\\to\\program.exe"
} else {
    "/path/to/game"
};

pub const PROCESS_PLACEHOLDER: &str = if cfg!(windows) {
    "e.g. game.exe"
} else {
    "e.g. game"
};

/// Monospace font family for code/paths/timers.
pub fn mono_font() -> &'static str {
    #[cfg(windows)]
    {
        "Cascadia Code"
    }
    #[cfg(not(windows))]
    {
        "monospace"
    }
}

/// Open a folder in the system file manager, or a file in its default app.
#[cfg(windows)]
pub fn open_path(path: &Path) {
    open_with_verb(path, "open");
}

/// Open an existing directory in Explorer (never runs executables or URIs).
#[cfg(windows)]
pub fn open_folder(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("Folder not found: {}", dir.display()));
    }
    open_with_verb(dir, "explore");
    Ok(())
}

#[cfg(windows)]
fn open_with_verb(path: &Path, verb_name: &'static str) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let path = path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("open-path".into())
        .spawn(move || {
            let file: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            let verb: Vec<u16> = verb_name.encode_utf16().chain(Some(0)).collect();
            // SAFETY: both strings are NUL-terminated and outlive the call; the
            // null HWND/params/directory are documented as optional. COM is
            // initialized and released on this thread only.
            let code = unsafe {
                let com = CoInitializeEx(
                    std::ptr::null(),
                    (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as _,
                );
                let r = ShellExecuteW(
                    std::ptr::null_mut(),
                    verb.as_ptr(),
                    file.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                ) as isize;
                if com >= 0 {
                    CoUninitialize();
                }
                r
            };
            // Values up to 32 are errors (SE_ERR_* / ERROR_*).
            if code <= 32 {
                log::warn!("open_path failed for {} (code {code})", path.display());
            }
        });
    if let Err(e) = spawned {
        log::warn!("open_path: couldn't start a thread: {e}");
    }
}

#[cfg(not(windows))]
pub fn open_folder(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("Folder not found: {}", dir.display()));
    }
    open_path(dir);
    Ok(())
}

#[cfg(not(windows))]
pub fn open_path(path: &Path) {
    let path = path.to_path_buf();
    let spawned = std::thread::Builder::new()
        .name("open-path".into())
        .spawn(move || {
            let cmd = if cfg!(target_os = "macos") {
                "open"
            } else {
                "xdg-open"
            };
            match std::process::Command::new(cmd)
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
            {
                Ok(st) if st.success() => {}
                Ok(st) => log::warn!("open_path ({cmd}) exited with {st} for {}", path.display()),
                Err(e) => log::warn!("open_path ({cmd}) failed for {}: {e}", path.display()),
            }
        });
    if let Err(e) = spawned {
        log::warn!("open_path: couldn't start a thread: {e}");
    }
}
