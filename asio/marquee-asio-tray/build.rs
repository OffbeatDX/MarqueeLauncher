//! Embeds the icons and an `asInvoker` manifest.
//!
//! Mirrors `slint-app/build.rs`, minus the Slint compile and the driver-DLL
//! embedding (that now lives in marquee-asio-admin's build script, so both apps
//! get the same bytes). The manifest is deliberately not elevated: registering
//! needs admin, and the app asks for it per-action via a `runas` relaunch.
//!
//! The manifest also opts into Common Controls v6: without it every button and
//! dropdown renders in the pre-XP classic style, and none of the visual-style
//! (and dark-mode) theming the settings window applies can take effect.

use marquee_build_version::Version;

fn main() {
    println!("cargo:rerun-if-env-changed=MARQUEE_SKIP_MANIFEST");
    println!("cargo:rerun-if-changed=build.rs");
    // The same answer the launcher's build script gets (see the
    // marquee-build-version crate), so a release ships two exes that agree on
    // what build they are, whichever is built first.
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let workspace = std::path::Path::new(&manifest).join("../..");
    let version = marquee_build_version::app_version(&workspace);
    println!("cargo:rustc-env=APP_VERSION={}", version.text);
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some()
        && std::env::var_os("MARQUEE_SKIP_MANIFEST").is_none()
    {
        embed_windows_resources(&version);
    }
}

const MANIFEST_XML: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <dependency>
    <dependentAssembly>
      <assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/>
    </dependentAssembly>
  </dependency>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2</dpiAwareness>
    </windowsSettings>
  </application>
</assembly>
"#;

fn embed_windows_resources(version: &Version) {
    // Marquee ASIO's own icon, a note on the suite's tile (resource 1: the exe and
    // the settings window), and the note alone for the notification area (resource
    // 2), where a tile would leave the glyph too small to read. Both are drawn by
    // slint-app/assets/make_icons.py.
    let (icon, tray) = ("assets/icon.ico", "assets/tray.ico");
    println!("cargo:rerun-if-changed={icon}");
    println!("cargo:rerun-if-changed={tray}");
    let mut res = winresource::WindowsResource::new();
    res.set_icon(icon);
    res.set_icon_with_id(tray, "2");
    res.set_manifest(MANIFEST_XML);
    set_version_resource(&mut res, version);
    if let Err(e) = res.compile() {
        println!("cargo:warning=winresource failed ({e}); embedding manifest only (no icon)");
        embed_manifest::embed_manifest(
            embed_manifest::new_manifest("MarqueeAsio.Tray")
                .requested_execution_level(embed_manifest::manifest::ExecutionLevel::AsInvoker),
        )
        .expect("failed to embed manifest");
    }
}

/// What Explorer shows under Properties > Details: the release number the
/// settings window shows, not the cargo package's `0.1.0`. Nothing here may
/// name the launcher, since this exe ships on its own.
fn set_version_resource(res: &mut winresource::WindowsResource, version: &Version) {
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
        .set("ProductName", "Marquee ASIO")
        .set("FileDescription", "Marquee ASIO")
        .set("CompanyName", "Offbeat")
        .set("LegalCopyright", "Copyright \u{a9} 2026 Offbeat")
        .set("InternalName", "MarqueeAsio")
        .set("OriginalFilename", "MarqueeAsio.exe");
}
