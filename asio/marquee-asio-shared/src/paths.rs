//! Well-known file locations shared by the driver and the apps that front it.
//!
//! These all live under a **fixed** `%APPDATA%\MarqueeASIO` directory. The
//! driver runs inside the game process and has no way to know where the user
//! put the app that configures it — which may be portable, and may be one of
//! two different apps — so the handoff point has to be a location every side
//! can compute from the environment alone.
//!
//! It is deliberately *not* under any one app's config directory: the driver is
//! its own product, usable with nothing but the tray app installed, and its
//! files shouldn't imply otherwise.

use std::path::PathBuf;

use crate::{DLL_NAME_X64, DLL_NAME_X86, HOST_NAME_X64, HOST_NAME_X86};

/// `%APPDATA%\MarqueeASIO` on Windows. Falls back to XDG config / temp on
/// non-Windows platforms so tests or accidental callers never touch `.`.
pub fn asio_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("MarqueeASIO"))
            .unwrap_or_else(|| PathBuf::from("."))
    }
    #[cfg(not(windows))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            let p = PathBuf::from(xdg);
            if p.is_absolute() {
                return p.join("MarqueeASIO");
            }
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home).join(".config").join("MarqueeASIO");
        }
        std::env::temp_dir().join("MarqueeASIO")
    }
}

/// Directory the registered driver DLLs are extracted to.
/// `InprocServer32` points at absolute paths inside here.
pub fn driver_dir() -> PathBuf {
    asio_data_dir().join("driver")
}

/// Absolute path of the extracted 64-bit driver DLL.
pub fn dll_path_x64() -> PathBuf {
    driver_dir().join(DLL_NAME_X64)
}

/// Absolute path of the extracted 32-bit driver DLL.
pub fn dll_path_x86() -> PathBuf {
    driver_dir().join(DLL_NAME_X86)
}

/// Absolute path of the extracted 64-bit audio host.
pub fn host_path_x64() -> PathBuf {
    driver_dir().join(HOST_NAME_X64)
}

/// Absolute path of the extracted 32-bit audio host.
pub fn host_path_x86() -> PathBuf {
    driver_dir().join(HOST_NAME_X86)
}

/// Records which app extracted the DLLs sitting in [`driver_dir`], and what
/// they hash to. More than one app can register the driver, so "who put this
/// here" is a question the UI has to be able to answer.
pub fn driver_stamp_path() -> PathBuf {
    driver_dir().join("driver.json")
}

/// Config the launcher writes before each launch; the driver reads it at `init`.
pub fn config_path() -> PathBuf {
    asio_data_dir().join("asio.json")
}

/// The user's ASIO settings, shared between every app that fronts the driver
/// (the launcher and the tray app). Unlike [`config_path`] — which is a
/// one-shot handoff rewritten for each launch — this is the durable source of
/// truth, so whichever app the user reaches for shows the same values.
pub fn settings_path() -> PathBuf {
    asio_data_dir().join("asio-settings.json")
}

/// Status the driver writes once its stream is running; the launcher reads it to
/// show the "last session" line in settings.
pub fn status_path() -> PathBuf {
    asio_data_dir().join("asio-status.json")
}

/// The driver's own debug log (append-only, `.prev`-rotated).
pub fn driver_log_path() -> PathBuf {
    asio_data_dir().join("asio-driver.log")
}

/// Result of the last elevated (un)registration run, written by the elevated
/// child and read back by the launcher UI (the child has no console/IPC).
pub fn reg_result_path() -> PathBuf {
    asio_data_dir().join("asio-reg-result.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driver_paths_live_inside_driver_subdir() {
        let d = driver_dir();
        assert_eq!(dll_path_x64().parent(), Some(d.as_path()));
        assert_eq!(dll_path_x86().parent(), Some(d.as_path()));
        assert_eq!(host_path_x64().parent(), Some(d.as_path()));
        assert_eq!(host_path_x86().parent(), Some(d.as_path()));
        assert_eq!(driver_stamp_path().parent(), Some(d.as_path()));
    }
}
