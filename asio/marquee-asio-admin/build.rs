fn main() {
    emit_asio_dlls();
}

/// Bake the two Marquee ASIO driver DLLs into whatever links this crate, so an
/// app can extract and register them without shipping loose files.
/// `create-release.bat` builds the driver first and sets these env vars; a plain
/// dev build leaves them unset, in which case the generated slices are empty and
/// registration reports the driver as unavailable in this build.
///
/// This lives here rather than in each app's own `build.rs` so the launcher and
/// the tray app can't end up embedding different bytes.
fn emit_asio_dlls() {
    let out = std::env::var("OUT_DIR").expect("OUT_DIR");
    let dst = std::path::Path::new(&out).join("asio_dlls.rs");
    let mut src = String::new();
    for (var, name) in [
        ("MARQUEE_ASIO_DLL_X64", "DLL_X64"),
        ("MARQUEE_ASIO_DLL_X86", "DLL_X86"),
        ("MARQUEE_ASIO_HOST_X64", "HOST_X64"),
        ("MARQUEE_ASIO_HOST_X86", "HOST_X86"),
    ] {
        println!("cargo:rerun-if-env-changed={var}");
        match std::env::var(var) {
            Ok(p) if !p.trim().is_empty() => {
                let meta = std::fs::metadata(&p).unwrap_or_else(|e| {
                    panic!("{var} points to unreadable path '{p}': {e}");
                });
                assert!(meta.len() > 0, "{var} points to an empty file '{p}'");
                println!("cargo:rerun-if-changed={p}");
                let p = p.replace('\\', "/"); // forward slashes are safe in include_bytes! literals
                src.push_str(&format!(
                    "pub static {name}: &[u8] = include_bytes!(\"{p}\");\n"
                ));
            }
            _ => src.push_str(&format!("pub static {name}: &[u8] = &[];\n")),
        }
    }
    std::fs::write(&dst, src).expect("write asio_dlls.rs");
}
