//! Everything an app needs to *administer* the Marquee ASIO driver, shared by
//! the apps that front it.
//!
//! Two of them exist — Marquee Launcher and the standalone tray app — and both
//! register the driver, pick its downstream route, and offer "start with
//! Windows". None of that belongs in `marquee-asio-shared`: that crate is
//! linked into the driver DLL itself, which is loaded into the game process and
//! has no business carrying registry, COM-enumeration or SHA-256 code.
//!
//! The split is therefore by *audience*, not by topic:
//!
//! * [`marquee_asio_shared`] — what the driver and its host apps must agree on.
//! * this crate — what the host apps need and the driver must not carry.
//!
//! The driver DLL bytes are embedded here (see `build.rs`) rather than in each
//! app, so the launcher and the tray app can never ship different drivers.

#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

pub mod audiodev;
pub mod autostart;
pub mod reg;
