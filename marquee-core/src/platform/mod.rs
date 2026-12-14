//! Platform capabilities, copy, and Windows shell helpers.

pub mod autostart;
pub mod instance;

use std::path::Path;

pub const HAS_ASIO: bool = true;
pub const HAS_ARCADE: bool = true;
pub const HAS_SUBSCREEN: bool = true;
pub const HAS_ROTATION: bool = true;
pub const HAS_SOUNDS: bool = true;

pub const AUTOSTART_LABEL: &str = "Start with Windows";
pub const PROGRAM_HINT: &str = ".exe, .bat, or .ps1";
pub const PROGRAM_PLACEHOLDER: &str = "C:\\path\\to\\program.exe";
pub const PROCESS_PLACEHOLDER: &str = "e.g. game.exe";

/// Monospace font family for code/paths/timers.
pub fn mono_font() -> &'static str {
    "Cascadia Code"
}

/// Open a folder in Explorer, or a file in its default app.
pub fn open_path(path: &Path) {
    open_path_with_result(path, |_| {});
}

/// Report shell acceptance, including failure to start the worker.
pub fn open_path_with_result(path: &Path, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    open_with_verb(path, "open", done);
}

/// Open an existing directory in Explorer (never runs executables or URIs).
pub fn open_folder(dir: &Path) -> Result<(), String> {
    if !dir.is_dir() {
        return Err(format!("Folder not found: {}", dir.display()));
    }
    open_with_verb(dir, "explore", |_| {});
    Ok(())
}

fn open_with_verb(
    path: &Path,
    verb_name: &'static str,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let path = path.to_path_buf();
    let callback = std::sync::Arc::new(std::sync::Mutex::new(Some(done)));
    let worker = callback.clone();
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
            let result = if code <= 32 {
                log::warn!("open_path failed for {} (code {code})", path.display());
                Err(format!(
                    "Windows could not open {} (code {code})",
                    path.display()
                ))
            } else {
                Ok(())
            };
            if let Some(done) = worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            {
                done(result);
            }
        });
    if let Err(e) = spawned {
        log::warn!("open_path: couldn't start a thread: {e}");
        if let Some(done) = callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            done(Err(e.to_string()));
        }
    }
}
