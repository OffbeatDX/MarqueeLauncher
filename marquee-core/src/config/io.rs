use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use super::paths::{config_dir, ensure_parent};

/// Paths that existed on disk but could not be read (e.g. locked by an AV/sync
/// tool). Never overwrite them with defaults until a later load succeeds.
static PROTECTED: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

pub(super) fn is_protected(path: &Path) -> bool {
    PROTECTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .is_some_and(|s| s.contains(path))
}

fn mark_protected(path: &Path) {
    PROTECTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_with(HashSet::new)
        .insert(path.to_path_buf());
}

fn clear_protected(path: &Path) {
    if let Some(set) = PROTECTED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_mut()
    {
        set.remove(path);
    }
}

fn free_sibling(path: &Path, suffix: &str) -> PathBuf {
    let first = sibling(path, suffix);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = suffix.rsplit_once('.').unwrap_or((suffix, ""));
    for n in 2..100 {
        let candidate = if ext.is_empty() {
            sibling(path, &format!("{stem}.{n}"))
        } else {
            sibling(path, &format!("{stem}.{n}.{ext}"))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

pub trait PersistedFile: Serialize + DeserializeOwned + Default {
    const FILE_NAME: &'static str;
    const CURRENT_VERSION: u32;
    #[allow(clippy::type_complexity)]
    const MIGRATIONS: &'static [fn(&mut Value) -> Result<(), String>];
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".");
    s.push(suffix);
    PathBuf::from(s)
}

/// A config file that was on disk but couldn't be used, so defaults were
/// loaded in its place. Only the log said so before, and the user was left
/// looking at an empty library; `Config::load_problems` carries this to the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadProblem {
    pub file: &'static str,
    /// The file name the unusable file was kept under, beside the original.
    /// `None` when it could neither be moved nor copied aside.
    pub kept_as: Option<String>,
}

impl LoadProblem {
    /// One line for a toast. The reason is in the log, which this points at.
    pub fn message(&self) -> String {
        match &self.kept_as {
            Some(kept) => format!(
                "Couldn't load {}: kept it as {kept} and started with defaults. Details are in launcher.log.",
                self.file
            ),
            None => format!(
                "Couldn't load {} or set it aside: started with defaults. Details are in launcher.log.",
                self.file
            ),
        }
    }
}

/// Set an unusable file aside under `suffix`, so the baseline write that
/// follows a failed load can't replace it. A rename can fail for the reason the
/// read did (another program holding the file open), so a copy is tried next.
fn quarantine(path: &Path, suffix: &str, name: &'static str, why: &str) -> LoadProblem {
    let dst = free_sibling(path, suffix);
    let kept = std::fs::rename(path, &dst).or_else(|_| std::fs::copy(path, &dst).map(drop));
    match &kept {
        Ok(()) => log::warn!(
            "{name}: {why}; moved to {} and loaded defaults",
            dst.display()
        ),
        Err(e) => {
            mark_protected(path);
            log::error!(
                "{name}: {why}; couldn't move it to {} ({e}); left untouched and loaded defaults",
                dst.display()
            );
        }
    }
    LoadProblem {
        file: name,
        kept_as: kept
            .ok()
            .and_then(|()| dst.file_name().map(|n| n.to_string_lossy().into_owned())),
    }
}

pub fn load_in<T: PersistedFile>(dir: &Path, known_good: &mut bool) -> (T, Option<LoadProblem>) {
    load_path_reporting::<T>(&dir.join(T::FILE_NAME), known_good)
}

pub fn save_file<T: PersistedFile>(value: &T, known_good: &mut bool) -> Result<(), String> {
    save_in::<T>(&config_dir(), value, known_good)
}

pub fn save_in<T: PersistedFile>(
    dir: &Path,
    value: &T,
    known_good: &mut bool,
) -> Result<(), String> {
    save_path::<T>(&dir.join(T::FILE_NAME), value, known_good)
}

/// [`load_path_reporting`] without the report: a file that can't be used is
/// still set aside and logged.
#[cfg(test)]
pub fn load_path<T: PersistedFile>(path: &Path, known_good: &mut bool) -> T {
    load_path_reporting(path, known_good).0
}

/// Load `path`, or defaults when it is missing or unusable. An unusable file
/// is set aside and comes back as the [`LoadProblem`]; a missing one is a
/// fresh start and no problem.
pub fn load_path_reporting<T: PersistedFile>(
    path: &Path,
    known_good: &mut bool,
) -> (T, Option<LoadProblem>) {
    *known_good = false;
    match try_load::<T>(path) {
        Ok(Some(value)) => {
            *known_good = true;
            (value, None)
        }
        Ok(None) => (T::default(), None),
        Err(problem) => (T::default(), Some(problem)),
    }
}

/// `Ok(None)` when there is no file. An `Err` has already been quarantined.
fn try_load<T: PersistedFile>(path: &Path) -> Result<Option<T>, LoadProblem> {
    let name = T::FILE_NAME;
    clear_protected(path);

    // Only a missing file means "start fresh". Any other read failure (a scanner
    // or sync client holding the file at boot, an ACL problem) leaves the file
    // untouched and protected from writes rather than replacing it with defaults.
    let bytes = match read_with_retry(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            mark_protected(path);
            log::error!(
                "{name}: couldn't be read ({e}); left untouched at {} and loaded defaults",
                path.display()
            );
            return Err(LoadProblem {
                file: name,
                kept_as: None,
            });
        }
    };
    // Hand-editing is a supported recovery path, and some editors add a BOM.
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    let text = match std::str::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            return Err(quarantine(
                path,
                "corrupt.json",
                name,
                &format!("isn't UTF-8 ({e})"),
            ));
        }
    };

    let mut value: Value = match json5::from_str(text) {
        Ok(v) => v,
        Err(e) => {
            return Err(quarantine(
                path,
                "corrupt.json",
                name,
                &format!("failed to parse ({e})"),
            ));
        }
    };

    let version = value.get("version").and_then(Value::as_u64).unwrap_or(0);
    if version == 0 {
        return Err(quarantine(
            path,
            "unversioned.json",
            name,
            "has no schema version",
        ));
    }
    if version > u64::from(T::CURRENT_VERSION) {
        return Err(quarantine(
            path,
            &format!("v{version}.json"),
            name,
            &format!(
                "is version {version}, newer than supported {}",
                T::CURRENT_VERSION
            ),
        ));
    }

    // Both failures below keep the user's file: it's moved aside, under the
    // version it was written at, before defaults load. Left in place, the
    // caller's baseline write (anything not known-good) would replace it.
    let unmigrated = format!("v{version}.unmigrated.json");
    let mut v = version as u32;
    while v < T::CURRENT_VERSION {
        let Some(migrate) = T::MIGRATIONS.get((v - 1) as usize) else {
            // CURRENT_VERSION was bumped without adding the matching migration fn. Degrade to
            // defaults rather than panicking on startup with an out-of-bounds index.
            return Err(quarantine(
                path,
                &unmigrated,
                name,
                &format!("has no migration registered for v{v}→v{}", v + 1),
            ));
        };
        if let Err(e) = migrate(&mut value) {
            return Err(quarantine(
                path,
                &unmigrated,
                name,
                &format!("failed to migrate v{v}→v{} ({e})", v + 1),
            ));
        }
        v += 1;
    }
    if let Some(obj) = value.as_object_mut() {
        obj.insert("version".to_string(), Value::from(T::CURRENT_VERSION));
    }

    serde_json::from_value::<T>(value).map(Some).map_err(|e| {
        quarantine(
            path,
            "corrupt.json",
            name,
            &format!("didn't match the schema ({e})"),
        )
    })
}

const MAX_CONFIG_BYTES: u64 = 32 * 1024 * 1024;

/// Sharing violations at startup are usually transient (AV scan, backup agent),
/// so give the holder a moment before treating the file as unreadable.
fn read_with_retry(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut attempt = 0;
    loop {
        if let Ok(meta) = std::fs::metadata(path) {
            if meta.len() > MAX_CONFIG_BYTES {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("config file exceeds {MAX_CONFIG_BYTES} bytes"),
                ));
            }
        }
        match std::fs::read(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

pub fn save_path<T: PersistedFile>(
    path: &Path,
    value: &T,
    known_good: &mut bool,
) -> Result<(), String> {
    super::saver::flush();
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    write_bytes(path, text.as_bytes(), known_good).map_err(|e| format!("{}: {e}", T::FILE_NAME))
}

/// Crash-safe write of already-serialized bytes: back up the previous good file,
/// then temp + fsync + rename. Shared by the synchronous `save_path` and the
/// background config writer so both honor the same durability guarantees.
pub(crate) fn write_bytes(path: &Path, bytes: &[u8], known_good: &mut bool) -> Result<(), String> {
    if is_protected(path) {
        return Err(
            "original file couldn't be loaded; resolve it and choose Settings > Reload".into(),
        );
    }
    ensure_parent(path);
    if *known_good && path.exists() {
        let _ = std::fs::copy(path, sibling(path, "bak"));
    }
    match atomic_write(path, bytes) {
        Ok(()) => {
            *known_good = true;
            Ok(())
        }
        Err(e) => {
            // Do NOT fall back to a plain in-place write: that is the one path that can
            // tear the live file on power loss (arcade cabinets get hard-cut). Keep the
            // last good file untouched and let the caller retry on the next save.
            Err(format!("atomic write failed ({e}); kept previous file"))
        }
    }
}

/// Temp file beside the target, fsync, rename over it: the same routine the
/// driver's handoff files use, so there is one implementation to get right.
fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    marquee_asio_shared::atomic_write(path, bytes)
}
