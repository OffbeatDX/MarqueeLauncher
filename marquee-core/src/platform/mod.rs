//! Platform capabilities, copy, and Windows shell helpers.

#[cfg_attr(target_os = "linux", path = "autostart_linux.rs")]
pub mod autostart;
#[cfg_attr(target_os = "linux", path = "instance_linux.rs")]
pub mod instance;
#[cfg(target_os = "linux")]
pub(crate) mod rotation_linux;

use std::path::Path;

pub const HAS_ASIO: bool = cfg!(windows);
// Linux runners use the same upstream Spice2x executables as Windows.
pub const HAS_SPICE_UPDATER: bool = cfg!(any(windows, target_os = "linux"));
pub const HAS_ARCADE: bool = true;
pub const HAS_SUBSCREEN: bool = cfg!(any(windows, target_os = "linux"));
// Remapping a touchscreen to a monitor uses user32 ordinal 2532.
pub const HAS_TOUCH_ROUTING: bool = cfg!(windows);
pub fn has_rotation() -> bool {
    #[cfg(target_os = "linux")]
    {
        rotation_linux::available()
    }
    #[cfg(not(target_os = "linux"))]
    {
        cfg!(windows)
    }
}
pub const HAS_SOUNDS: bool = cfg!(any(windows, target_os = "linux"));

#[cfg(target_os = "linux")]
pub const AUTOSTART_LABEL: &str = "Start at login";
#[cfg(windows)]
pub const AUTOSTART_LABEL: &str = "Start with Windows";
#[cfg(target_os = "linux")]
pub const PROGRAM_HINT: &str = "Executable, script, or Windows .exe via Wine";
#[cfg(windows)]
pub const PROGRAM_HINT: &str = ".exe, .bat, or .ps1";
#[cfg(target_os = "linux")]
pub const PROGRAM_PLACEHOLDER: &str = "/path/to/program";
#[cfg(windows)]
pub const PROGRAM_PLACEHOLDER: &str = "C:\\path\\to\\program.exe";
#[cfg(target_os = "linux")]
pub const PROCESS_PLACEHOLDER: &str = "e.g. game";
#[cfg(windows)]
pub const PROCESS_PLACEHOLDER: &str = "e.g. game.exe";

/// Monospace font family for code/paths/timers.
pub fn mono_font() -> &'static str {
    if cfg!(windows) {
        "Cascadia Code"
    } else {
        "monospace"
    }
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

/// Games and desktop helpers must not depend on the launcher's temporary mount.
#[cfg(target_os = "linux")]
pub(crate) fn linux_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    if let Some(dir) = std::env::var_os("APPDIR") {
        let fonts = Path::new(&dir).join("usr/share/marquee-launcher/fonts.conf");
        if std::env::var_os("FONTCONFIG_FILE").as_deref() == Some(fonts.as_os_str()) {
            cmd.env_remove("FONTCONFIG_FILE");
        }
        for var in [
            "APPDIR",
            "APPIMAGE",
            "OWD",
            "ARGV0",
            "APPIMAGE_EXTRACT_AND_RUN",
        ] {
            cmd.env_remove(var);
        }
    }
    cmd
}

#[cfg(target_os = "linux")]
fn open_with_verb(path: &Path, _: &str, done: impl FnOnce(Result<(), String>) + Send + 'static) {
    let path = path.to_owned();
    std::thread::spawn(move || {
        let result = linux_command("xdg-open")
            .arg(&path)
            .status()
            .map_err(|e| format!("Cannot run xdg-open: {e}"))
            .and_then(|s| {
                if s.success() {
                    Ok(())
                } else {
                    Err(format!("Cannot open {} ({s})", path.display()))
                }
            });
        done(result);
    });
}

#[cfg(windows)]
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
