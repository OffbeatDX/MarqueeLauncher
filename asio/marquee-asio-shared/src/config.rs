//! `AsioConfig` — the launcher → driver handoff, serialized to `asio.json`.
//!
//! # Routing model
//!
//! The game outputs to the Marquee ASIO driver, which routes audio two ways:
//!
//! * **Primary** (the "A1" bus) — the low-latency path the player hears: another
//!   ASIO driver that Marquee ASIO hosts downstream (e.g. "Focusrite USB ASIO"),
//!   named by [`AsioConfig::output_asio_driver`]. Zero-copy passthrough, so the
//!   downstream hardware clock drives everything.
//! * **Mirror** (the "B1" bus) — a shared-mode WASAPI render to a device OBS can
//!   capture. Enabled by [`AsioConfig::mirror_enabled`] and pointed at
//!   [`AsioConfig::mirror_device_id`].
//!
//! There is deliberately no WASAPI *primary* route. Bridging the game's ASIO
//! callback to a WASAPI device means bridging two clock domains, and bm2dx's
//! `bufferSwitch` can stall ~10 ms (fixed timeout) — longer than a small WASAPI
//! period — so it glitches no matter how the bridge is paced. For WASAPI output
//! the game's own native path (`-iidxsounddevice wasapi`) is the right answer.

use serde::{Deserialize, Serialize};

/// What the launcher tells the driver to do for the game about to launch.
///
/// Every field is `#[serde(default)]` so a driver reading a config written by a
/// different launcher version degrades gracefully rather than failing to parse.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsioConfig {
    // --- Primary: the downstream ASIO driver we host ---
    /// Downstream ASIO driver name to host (e.g. "Focusrite USB ASIO").
    pub output_asio_driver: String,

    // --- Mirror / OBS bus (always shared-mode WASAPI) ---
    /// Enable the OBS-capture mirror stream.
    pub mirror_enabled: bool,
    /// WASAPI endpoint id OBS captures (e.g. a spare output or virtual cable).
    pub mirror_device_id: String,

    // --- Volume (0..=100%) ---
    // Starting values only. Once running, the driver follows the live
    // shared-memory block (see `volume`) so the second-screen sliders take
    // effect immediately; these are the fallback when that can't be opened.
    /// Level applied to the audio the player hears.
    pub output_volume: u32,
    /// Level applied to the OBS mirror feed, independent of `output_volume`.
    pub loopback_volume: u32,

    // --- Common ---
    /// Requested ASIO buffer size in frames. `0` = let the driver pick.
    pub buffer_frames: u32,
    /// Requested sample rate in Hz. `0` = follow the device / game.
    pub sample_rate: u32,
    /// Driver log verbosity: `"off"`, `"error"`, `"info"`, or `"debug"`.
    pub log_level: String,
    /// Context only, for the driver log.
    pub game_id: String,
    pub game_name: String,
}

impl Default for AsioConfig {
    fn default() -> Self {
        Self {
            output_asio_driver: String::new(),
            mirror_enabled: false,
            mirror_device_id: String::new(),
            output_volume: 100,
            loopback_volume: 100,
            buffer_frames: 0,
            sample_rate: 0,
            log_level: "info".to_string(),
            game_id: String::new(),
            game_name: String::new(),
        }
    }
}

impl AsioConfig {
    /// Apply a per-game override in place, taking any `Some` fields from it.
    pub fn apply_override(&mut self, ov: &GameAsioOverride) {
        if let Some(drv) = &ov.output_asio_driver {
            self.output_asio_driver = drv.clone();
        }
        if let Some(frames) = ov.buffer_frames {
            self.buffer_frames = frames;
        }
    }
}

/// Per-game overrides layered on top of the global settings by the launcher
/// before the merged [`AsioConfig`] is written. `None` fields inherit the global
/// value. Lives in the launcher's `library.json`, hence `Option`s.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GameAsioOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_asio_driver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_frames: Option<u32>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_auto_buffer_no_driver() {
        let c = AsioConfig::default();
        assert_eq!(c.output_asio_driver, "");
        assert_eq!(c.buffer_frames, 0);
        assert!(!c.mirror_enabled);
    }

    #[test]
    fn tolerates_unknown_and_missing_fields() {
        // Includes fields from the removed WASAPI route, which older launchers
        // still write — they must be ignored, not rejected.
        let json = r#"{ "output_asio_driver": "drv-1", "route_kind": "wasapi",
                        "output_device_id": "dev-1", "exclusive": true, "future_field": 42 }"#;
        let c: AsioConfig = serde_json::from_str(json).unwrap();
        assert_eq!(c.output_asio_driver, "drv-1");
        assert_eq!(c.mirror_device_id, "");
        assert_eq!(c.buffer_frames, 0); // default preserved
    }

    #[test]
    fn override_takes_only_some_fields() {
        let mut c = AsioConfig::default();
        let ov = GameAsioOverride {
            output_asio_driver: Some("Focusrite USB ASIO".into()),
            buffer_frames: None,
        };
        c.apply_override(&ov);
        assert_eq!(c.output_asio_driver, "Focusrite USB ASIO");
        assert_eq!(c.buffer_frames, 0); // untouched (None)
    }

    #[test]
    fn round_trips() {
        let c = AsioConfig {
            output_asio_driver: "Focusrite USB ASIO".into(),
            mirror_enabled: true,
            mirror_device_id: "obs-cable".into(),
            output_volume: 80,
            loopback_volume: 60,
            buffer_frames: 256,
            sample_rate: 44100,
            log_level: "debug".into(),
            game_id: "g".into(),
            game_name: "SDVX".into(),
        };
        let s = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<AsioConfig>(&s).unwrap(), c);
    }
}
