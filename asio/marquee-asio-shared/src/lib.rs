//! Shared surface between the apps that front the **Marquee ASIO** driver and
//! the in-process driver DLL itself.
//!
//! The driver runs inside the *host application's* process (a DAW, a player,
//! a game) and cannot talk to the app that configures it directly, so everything
//! they agree on is expressed here: the frozen COM
//! identity, the registry key paths, the well-known handoff file locations, and
//! the JSON schemas ([`AsioConfig`] app → driver, [`AsioStatus`] driver → app).
//!
//! Two apps front the driver — the launcher and the standalone tray app — so
//! this crate also owns the settings they share ([`AsioSettings`]) and the two
//! channels that keep them in step: the file itself, and the live volume block.
//!
//! The COM `GUID` is exposed as its raw fields rather than a platform type, so
//! the schema and path logic stay portable. The one platform-specific corner is
//! [`volume`], the live-volume shared-memory block, which needs real Win32 and
//! is stubbed out elsewhere.
//!
//! ASIO is a trademark of Steinberg Media Technologies GmbH. This crate does not
//! include or derive from the Steinberg ASIO SDK; the ABI is reimplemented
//! clean-room in the driver crate.

// Linked into the driver DLL: every unsafe block says why it holds.
#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

pub mod atomic;
mod config;
mod paths;
mod settings;
mod status;
pub mod volume;

pub use atomic::{atomic_write, atomic_write_json};
pub use config::{AsioConfig, GameAsioOverride};
pub use paths::*;
pub use settings::{AsioSettings, SharedSettings, BUFFER_CHOICES};
pub use status::AsioStatus;
pub use volume::VolumeShare;

/// The driver name as it appears to ASIO hosts and under `SOFTWARE\ASIO\<name>`.
/// Hosts select it by this exact string; it's what the user picks in their app.
pub const DRIVER_NAME: &str = "Marquee ASIO";

/// Human-readable description written to the registry.
pub const DRIVER_DESCRIPTION: &str = "Marquee ASIO";

/// Frozen CLSID for the driver's COM class — **never change this**, or every
/// existing registration goes stale. Braced, uppercase: the registry format.
pub const CLSID_STR: &str = "{393A0064-0A6C-4D70-8AE9-1995424B962E}";

/// The same CLSID as raw `GUID` fields, so the driver can construct the
/// `windows_sys::core::GUID` without this crate depending on `windows-sys`.
pub const CLSID_DATA1: u32 = 0x393A_0064;
pub const CLSID_DATA2: u16 = 0x0A6C;
pub const CLSID_DATA3: u16 = 0x4D70;
pub const CLSID_DATA4: [u8; 8] = [0x8A, 0xE9, 0x19, 0x95, 0x42, 0x4B, 0x96, 0x2E];

/// Registry key (relative to `HKLM`) listing the driver for ASIO hosts.
/// The full path is `HKLM\SOFTWARE\ASIO\Marquee ASIO`.
pub const ASIO_REG_KEY: &str = "SOFTWARE\\ASIO\\Marquee ASIO";

/// InprocServer32 key (relative to `HKLM`) for the driver's COM class.
pub fn clsid_inproc_key() -> String {
    format!("Software\\Classes\\CLSID\\{CLSID_STR}\\InprocServer32")
}

/// DLL file name for the 64-bit driver (loaded by 64-bit hosts).
pub const DLL_NAME_X64: &str = "marquee_asio_x64.dll";

/// DLL file name for the 32-bit driver (loaded by 32-bit hosts).
pub const DLL_NAME_X86: &str = "marquee_asio_x86.dll";

/// Audio host executables, installed beside the DLLs. Each DLL starts the host
/// of its own bitness, which loads the vendor driver of that bitness.
pub const HOST_NAME_X64: &str = "MarqueeAsioHost64.exe";
pub const HOST_NAME_X86: &str = "MarqueeAsioHost32.exe";

/// Encode a UTF-8 string slice as a NUL-terminated UTF-16 buffer for Win32 APIs.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clsid_string_matches_raw_fields() {
        // Rebuild the braced string from the raw fields and compare to CLSID_STR,
        // so the two representations can never silently drift apart.
        let d4 = CLSID_DATA4;
        let rebuilt = format!(
            "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
            CLSID_DATA1,
            CLSID_DATA2,
            CLSID_DATA3,
            d4[0],
            d4[1],
            d4[2],
            d4[3],
            d4[4],
            d4[5],
            d4[6],
            d4[7],
        );
        assert_eq!(rebuilt, CLSID_STR);
    }

    #[test]
    fn inproc_key_contains_clsid() {
        assert!(clsid_inproc_key().contains(CLSID_STR));
        assert!(clsid_inproc_key().ends_with("InprocServer32"));
    }
}
