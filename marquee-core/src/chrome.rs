//! Prefer the desktop font when Segoe UI is unavailable.
pub fn ui_font() -> &'static str {
    if cfg!(windows) {
        "Segoe UI"
    } else {
        "sans-serif"
    }
}
