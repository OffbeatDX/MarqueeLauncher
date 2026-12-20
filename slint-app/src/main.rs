// A GUI-subsystem exe in release, so starting it from Explorer opens no
// console window. Debug builds keep the console: panics and a failed startup
// print there as well as to the log, which is handy while developing.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// Same rule as the driver crates: every `unsafe` block says why it holds.
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

fn main() -> Result<(), slint::PlatformError> {
    #[cfg(target_os = "linux")]
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--version")
    {
        println!("Marquee Launcher {}", env!("APP_VERSION"));
        return Ok(());
    }

    // A release build has no console to print a returned error to: log it.
    marquee_slint::run().inspect_err(|e| log::error!("exiting on error: {e}"))
}
