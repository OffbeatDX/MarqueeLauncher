//! Minimal append-only file logger for the driver.
//!
//! The driver has no console (it lives in the game process), so all diagnostics
//! go to `%APPDATA%\MarqueeASIO\asio-driver.log`. Logging must never panic
//! and must never block the render path, so the render thread only logs at
//! stream setup/teardown, never inside the per-buffer callback.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Level {
    Off = 0,
    Error = 1,
    Info = 2,
    Debug = 3,
}

impl Level {
    pub fn parse(s: &str) -> Level {
        match s.trim().to_ascii_lowercase().as_str() {
            "off" => Level::Off,
            "error" => Level::Error,
            "debug" => Level::Debug,
            _ => Level::Info,
        }
    }
    fn tag(self) -> &'static str {
        match self {
            Level::Off => "OFF",
            Level::Error => "ERROR",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }
}

pub struct Logger {
    level: Level,
    file: Mutex<Option<File>>,
}

impl Logger {
    /// Open (creating/rotating) the log at `path`. On any IO failure the logger
    /// degrades to a no-op rather than propagating an error.
    pub fn open(path: PathBuf, level: Level) -> Logger {
        if level == Level::Off {
            return Logger {
                level,
                file: Mutex::new(None),
            };
        }
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Rotate a prior log aside so each session starts fresh but the previous
        // run is still inspectable (mirrors the launcher's reset_log()).
        if path.exists() {
            let mut prev = path.clone().into_os_string();
            prev.push(".prev");
            let _ = std::fs::rename(&path, PathBuf::from(prev));
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        Logger {
            level,
            file: Mutex::new(file),
        }
    }

    pub fn log(&self, level: Level, msg: &str) {
        if level > self.level || self.level == Level::Off {
            return;
        }
        let mut guard = match self.file.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(f) = guard.as_mut() {
            let ts = timestamp_millis();
            let _ = writeln!(f, "[{ts}] {} {msg}", level.tag());
            let _ = f.flush();
        }
    }

    pub fn error(&self, msg: &str) {
        self.log(Level::Error, msg);
    }
    pub fn info(&self, msg: &str) {
        self.log(Level::Info, msg);
    }
}

impl Default for Logger {
    fn default() -> Self {
        Logger {
            level: Level::Off,
            file: Mutex::new(None),
        }
    }
}

fn timestamp_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_ordering_filters() {
        assert!(Level::Error < Level::Info);
        assert!(Level::Info < Level::Debug);
    }

    #[test]
    fn parse_levels() {
        assert_eq!(Level::parse("OFF"), Level::Off);
        assert_eq!(Level::parse("debug"), Level::Debug);
        assert_eq!(Level::parse("nonsense"), Level::Info);
    }

    #[test]
    fn off_logger_is_noop() {
        let l = Logger::open(std::env::temp_dir().join("nope.log"), Level::Off);
        l.info("should not write");
        // No file handle held → nothing to assert beyond "did not panic".
        assert!(l.file.lock().unwrap().is_none());
    }
}
