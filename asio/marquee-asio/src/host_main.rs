#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    std::process::exit(marquee_asio::run_audio_host());
}

#[cfg(not(windows))]
fn main() {
    eprintln!("MarqueeAsioHost is Windows-only.");
    std::process::exit(1);
}
