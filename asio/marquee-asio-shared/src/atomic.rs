//! Crash-safe file replacement for the handoff files.
//!
//! These files are read by a *different process* — the driver inside the game,
//! or the peer app — with no locking between them. A plain `fs::write`
//! truncates first, so a reader that lands in the gap sees an empty or partial
//! file and falls back to defaults. Writing a temp file and renaming over the
//! target makes the swap atomic, so a reader sees either the old contents or
//! the new ones and never a half-written state.

use std::io;
use std::path::Path;

/// Write `bytes` to `path`, replacing it atomically. Creates the parent
/// directory if needed.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // Same directory as the target: `rename` is only atomic within a volume.
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let suffix = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), suffix));
    let write_res = (|| -> io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        // Without this the rename can be durable while the contents are not,
        // which on an unclean shutdown leaves a present-but-empty file.
        f.sync_all()
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    // std::fs::rename overwrites the destination on Windows.
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// [`atomic_write`] for pretty-printed JSON.
pub fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    atomic_write(path, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_through_a_missing_directory() {
        let dir = std::env::temp_dir().join(format!("marquee-atomic-{}", std::process::id()));
        let path = dir.join("nested").join("f.json");
        let _ = std::fs::remove_dir_all(&dir);

        atomic_write(&path, b"hello").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello");

        // Replacing an existing file leaves no temp behind.
        atomic_write(&path, b"goodbye!").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"goodbye!");
        let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(entries, ["f.json"], "no temp files left behind");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
