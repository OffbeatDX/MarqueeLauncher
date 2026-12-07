//! `AsioStatus` — the driver → launcher report, serialized to `asio-status.json`.

use serde::{Deserialize, Serialize};

/// What the driver achieved for the most recent session. Written once the output
/// stream is running (and updated on reconfigure), read by the launcher to show
/// the "last session" line in settings, e.g. `exclusive · 48 kHz · 128 frames ·
/// ~6.5 ms`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsioStatus {
    /// Achieved output mode: `"exclusive"`, `"shared"`, or `"error"`.
    pub mode: String,
    /// Actual stream sample rate in Hz (e.g. 44100 or 48000).
    pub sample_rate: u32,
    /// Actual ASIO buffer size in frames.
    pub buffer_frames: u32,
    /// Reported round-trip-ish output latency in milliseconds.
    pub latency_ms: f32,
    /// Friendly name of the device that was actually opened.
    pub output_device_name: String,
    /// Whether the loopback (mirror) stream is running.
    pub mirror_active: bool,
    /// Present only when `mode == "error"`: what went wrong.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Unix-epoch seconds when this status was written (for staleness checks).
    pub written_unix: u64,
}

impl Default for AsioStatus {
    fn default() -> Self {
        Self {
            mode: String::new(),
            sample_rate: 0,
            buffer_frames: 0,
            latency_ms: 0.0,
            output_device_name: String::new(),
            mirror_active: false,
            error: None,
            written_unix: 0,
        }
    }
}

impl AsioStatus {
    /// One-line human summary for the settings panel. Returns `None` for an empty
    /// (never-written) status.
    pub fn summary(&self) -> Option<String> {
        if self.mode.is_empty() {
            return None;
        }
        if self.mode == "error" {
            return Some(format!(
                "error: {}",
                self.error.as_deref().unwrap_or("unknown")
            ));
        }
        let khz = self.sample_rate as f32 / 1000.0;
        let mirror = if self.mirror_active {
            " · loopback on"
        } else {
            ""
        };
        Some(format!(
            "{} · {:.1} kHz · {} frames · ~{:.1} ms{}",
            self.mode, khz, self.buffer_frames, self.latency_ms, mirror
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_status_has_no_summary() {
        assert_eq!(AsioStatus::default().summary(), None);
    }

    #[test]
    fn summary_formats_running_session() {
        let s = AsioStatus {
            mode: "exclusive".into(),
            sample_rate: 48000,
            buffer_frames: 128,
            latency_ms: 6.5,
            mirror_active: true,
            ..Default::default()
        };
        assert_eq!(
            s.summary().unwrap(),
            "exclusive · 48.0 kHz · 128 frames · ~6.5 ms · loopback on"
        );
    }

    #[test]
    fn summary_reports_error() {
        let s = AsioStatus {
            mode: "error".into(),
            error: Some("device busy".into()),
            ..Default::default()
        };
        assert_eq!(s.summary().unwrap(), "error: device busy");
    }

    #[test]
    fn round_trips() {
        let s = AsioStatus {
            mode: "shared".into(),
            sample_rate: 44100,
            buffer_frames: 256,
            latency_ms: 11.6,
            output_device_name: "Speakers".into(),
            mirror_active: false,
            error: None,
            written_unix: 123,
        };
        let j = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<AsioStatus>(&j).unwrap(), s);
    }
}
