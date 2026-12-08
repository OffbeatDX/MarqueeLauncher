//! "Start with Windows" (Registry Run key, shared with the tray app via
//! `marquee_asio_admin::autostart`).

/// The launcher's own Run-key value name.
pub const LAUNCHER_VALUE: &str = "MarqueeLauncher";

pub fn is_enabled(name: &str) -> bool {
    marquee_asio_admin::autostart::is_enabled(name)
}

pub fn set_enabled(name: &str, enable: bool) -> Result<(), String> {
    marquee_asio_admin::autostart::set_enabled(name, enable)
}
