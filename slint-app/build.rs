fn main() {
    println!("cargo:rerun-if-env-changed=MARQUEE_SKIP_MANIFEST");
    println!("cargo:rerun-if-env-changed=MARQUEE_EXEC_LEVEL");
    println!("cargo:rerun-if-changed=build.rs");
    // `YYYY.M.D.count` for a release, `YYYY.M.D-dev` for anything else: see
    // the marquee-build-version crate, which the tray app's build script asks
    // too, so a release's two exes agree on what build they are.
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let version = marquee_build_version::app_version(&std::path::Path::new(&manifest).join(".."));
    println!("cargo:rustc-env=APP_VERSION={}", version.text);
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some()
        && std::env::var_os("MARQUEE_SKIP_MANIFEST").is_none()
    {
        embed_windows_resources(&version);
    }
    if std::env::var("CARGO_CFG_WINDOWS").is_ok()
        && std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86")
    {
        println!("cargo:rustc-link-arg-bins=/LARGEADDRESSAWARE");
    }
    // The driver DLLs are embedded by marquee-asio-admin's build script, not
    // here — the tray app needs them too, and one copy means the two can't
    // register different bytes.
    // Emit Slint element debug info in debug/test builds so the headless E2E
    // harness (`i-slint-backend-testing`'s `ElementHandle`) can inspect and
    // click real UI elements without adding metadata to release binaries.
    let mut slint_cfg = slint_build::CompilerConfiguration::new();
    if std::env::var("PROFILE").as_deref() == Ok("debug") {
        slint_cfg = slint_cfg.with_debug_info(true);
    }
    slint_build::compile_with_config("ui/app.slint", slint_cfg).expect("Slint build failed");
}

#[cfg(windows)]
fn exec_level() -> &'static str {
    match std::env::var("MARQUEE_EXEC_LEVEL") {
        Ok(v) if v.eq_ignore_ascii_case("requireAdministrator") => "requireAdministrator",
        _ => "asInvoker",
    }
}

#[cfg(windows)]
fn manifest_xml(level: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="{level}" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#
    )
}

#[cfg(windows)]
fn embed_windows_resources(version: &marquee_build_version::Version) {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    let level = exec_level();
    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set_manifest(&manifest_xml(level));
    set_version_resource(&mut res, version, "Marquee Launcher", "MarqueeLauncher");
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource failed ({e}); embedding manifest only (no icon)");
        let exec = if level == "asInvoker" {
            embed_manifest::manifest::ExecutionLevel::AsInvoker
        } else {
            embed_manifest::manifest::ExecutionLevel::RequireAdministrator
        };
        embed_manifest::embed_manifest(
            embed_manifest::new_manifest("MarqueeLauncher.App").requested_execution_level(exec),
        )
        .expect("failed to embed manifest");
    }
}

/// What Explorer shows under Properties > Details. Left to itself winresource
/// fills these from the cargo package (`marquee-slint`, `1.0.0`), a third
/// version number that matched neither the About box nor the zip.
#[cfg(windows)]
fn set_version_resource(
    res: &mut winresource::WindowsResource,
    version: &marquee_build_version::Version,
    product: &str,
    file_stem: &str,
) {
    use winresource::VersionInfo;
    let number = version.resource_number();
    res.set_version_info(VersionInfo::FILEVERSION, number)
        .set_version_info(VersionInfo::PRODUCTVERSION, number)
        // VS_FF_PRERELEASE on anything that isn't a numbered release.
        .set_version_info(
            VersionInfo::FILEFLAGS,
            if version.release { 0 } else { 0x2 },
        )
        .set("FileVersion", &version.text)
        .set("ProductVersion", &version.text)
        .set("ProductName", product)
        .set("FileDescription", product)
        .set("CompanyName", "Offbeat")
        .set("LegalCopyright", "Copyright \u{a9} 2026 Offbeat")
        .set("InternalName", file_stem)
        .set("OriginalFilename", &format!("{file_stem}.exe"));
}
