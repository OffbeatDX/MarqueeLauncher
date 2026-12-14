//! Upgraded `MRG1` disk art cache storing straight RGBA8 pixels (native Slint
//! `Rgba8Pixel` layout) paired with precomputed accent colors so cache hits
//! load in a single read with zero channel swizzling or palette re-scans.

use crate::config;
use crate::palette::{accents, Rgb};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MAX_CACHE_EDGE: u32 = 8192;
pub const COVER_MAX_EDGE: u32 = 512;
pub const GRID_EDGES: [u32; 2] = [128, 256];
pub const BANNER_MAX_EDGE: u32 = 1600;

/// Ceiling on the bytes of `.rgba` entries the sweep after a prewarm leaves on
/// disk. A 512px cover is at most 1 MiB and a 1600px banner about 10 MiB, so this
/// holds every cover of a ~1000-game library plus the banners around it.
pub const CACHE_BUDGET_BYTES: u64 = 1024 * 1024 * 1024;

/// A cache hit whose entry was last written or touched longer ago than this gets
/// its mtime bumped, so the sweep's least-recently-used order sees it as in use
/// without a write on every read.
const TOUCH_AFTER: Duration = Duration::from_secs(60 * 60);

const MAGIC: &[u8; 4] = b"MRG1";
const HEADER_LEN: usize = 20;
const TMP_EXT: &str = "tmp";
pub type AccentPair = (Rgb, Rgb);

/// Decoded RGBA8 art ready for direct upload to Slint `SharedPixelBuffer`,
/// together with optional extracted primary/secondary accent colors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedArt {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub accents: Option<(Rgb, Rgb)>,
}

/// Reject UNC/network share and Windows device namespace paths so untrusted
/// `library.json` entries cannot trigger outbound SMB/NTLMv2 requests at boot.
pub fn is_unsafe_network_path(source: &str) -> bool {
    let trimmed = source.trim();
    trimmed.starts_with("\\\\") || trimmed.starts_with("//") || has_network_prefix(trimmed)
}

#[cfg(windows)]
fn has_network_prefix(path: &str) -> bool {
    use std::path::{Component, Prefix};
    match Path::new(path).components().next() {
        Some(Component::Prefix(p)) => matches!(
            p.kind(),
            Prefix::UNC(_, _) | Prefix::VerbatimUNC(_, _) | Prefix::DeviceNS(_)
        ),
        _ => false,
    }
}

#[cfg(not(windows))]
fn has_network_prefix(_path: &str) -> bool {
    false
}

fn key_path(source: &str, target: u32) -> PathBuf {
    key_in(&config::art_cache_dir(), source, target)
}

fn key_in(dir: &Path, source: &str, target: u32) -> PathBuf {
    key_from_stamp(dir, source, target, source_stamp(source))
}

fn source_stamp(source: &str) -> u128 {
    fs::metadata(source)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn key_from_stamp(dir: &Path, source: &str, target: u32, mtime: u128) -> PathBuf {
    let mut h = Sha256::new();
    h.update(source.as_bytes());
    h.update(mtime.to_le_bytes());
    h.update(target.to_le_bytes());
    let digest: [u8; 32] = h.finalize().into();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    dir.join(format!("{hex}.rgba"))
}

struct HeaderInfo {
    width: u32,
    height: u32,
    accents: Option<(Rgb, Rgb)>,
    pixel_bytes: usize,
}

fn parse_header(header: &[u8; HEADER_LEN], file_len: u64) -> Option<HeaderInfo> {
    if &header[0..4] != MAGIC {
        return None;
    }
    let width = u32::from_le_bytes(header[4..8].try_into().ok()?);
    let height = u32::from_le_bytes(header[8..12].try_into().ok()?);
    if width == 0 || height == 0 || width > MAX_CACHE_EDGE || height > MAX_CACHE_EDGE {
        return None;
    }
    let pixel_bytes = u64::from(width)
        .checked_mul(u64::from(height))?
        .checked_mul(4)?;
    let expected = pixel_bytes.checked_add(HEADER_LEN as u64)?;
    if file_len != expected {
        return None;
    }
    let pixel_bytes = usize::try_from(pixel_bytes).ok()?;
    let accents = match header[12] {
        0 => None,
        1 => Some((
            (header[13], header[14], header[15]),
            (header[16], header[17], header[18]),
        )),
        _ => return None,
    };
    Some(HeaderInfo {
        width,
        height,
        accents,
        pixel_bytes,
    })
}

/// Validate a cache entry by its 20-byte `MRG1` header and exact byte length
/// without allocating or reading pixel data.
pub fn has_valid_entry(p: &Path) -> bool {
    let Ok(mut f) = fs::File::open(p) else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    let mut header = [0u8; HEADER_LEN];
    if f.read_exact(&mut header).is_err() {
        return false;
    }
    parse_header(&header, meta.len()).is_some()
}

/// Read an `MRG1` cache entry directly into a single RGBA8 pixel buffer.
pub fn read_raw(p: &Path) -> Option<CachedArt> {
    read_entry(p, 0, read_vec).map(|(art, _)| art)
}

fn read_vec(info: &HeaderInfo, f: &mut fs::File) -> Option<CachedArt> {
    let mut rgba = vec![0u8; info.pixel_bytes];
    f.read_exact(&mut rgba).ok()?;
    Some(CachedArt {
        width: info.width,
        height: info.height,
        rgba,
        accents: info.accents,
    })
}

/// Validate the requested edge before allocating even for a well-formed file.
fn read_entry<T>(
    p: &Path,
    target: u32,
    read: impl FnOnce(&HeaderInfo, &mut fs::File) -> Option<T>,
) -> Option<(T, Option<SystemTime>)> {
    let mut f = fs::File::open(p).ok()?;
    let meta = f.metadata().ok()?;
    let len = meta.len();
    let mut header = [0u8; HEADER_LEN];
    f.read_exact(&mut header).ok()?;
    let info = parse_header(&header, len)?;
    if target != 0 && info.width.max(info.height) > target {
        return None;
    }
    Some((read(&info, &mut f)?, meta.modified().ok()))
}

/// Mark a hit entry as recently used for the sweep's LRU order, at most once per
/// `TOUCH_AFTER`.
fn touch_if_stale(p: &Path, modified: Option<SystemTime>) {
    let stale = modified
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > TOUCH_AFTER);
    if !stale {
        return;
    }
    if let Ok(f) = fs::File::options().write(true).open(p) {
        let _ = f.set_modified(SystemTime::now());
    }
}

fn write_raw(p: &Path, art: &CachedArt) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(dir) = p.parent() {
        if let Err(e) = fs::create_dir_all(dir) {
            log::warn!("art cache: couldn't create {}: {e}", dir.display());
            return;
        }
    }
    let mut header = [0u8; HEADER_LEN];
    header[0..4].copy_from_slice(MAGIC);
    header[4..8].copy_from_slice(&art.width.to_le_bytes());
    header[8..12].copy_from_slice(&art.height.to_le_bytes());
    if let Some((a, b)) = art.accents {
        header[12] = 1;
        header[13..16].copy_from_slice(&[a.0, a.1, a.2]);
        header[16..19].copy_from_slice(&[b.0, b.1, b.2]);
    }
    let tmp = p.with_extension(format!(
        "{}.{}.{TMP_EXT}",
        std::process::id(),
        SEQ.fetch_add(1, AtomicOrdering::Relaxed)
    ));
    let written = (|| -> std::io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(&header)?;
        f.write_all(&art.rgba)?;
        drop(f);
        fs::rename(&tmp, p)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        log::warn!("art cache: couldn't write {}: {e}", p.display());
    }
}

/// Decode `source` from disk, downscaling to at most `max_edge`, and extracting
/// palette accents directly from the RGBA8 pixels.
pub fn decode_rgba(source: &str, max_edge: u32) -> Option<CachedArt> {
    if source.trim().is_empty() || is_unsafe_network_path(source) {
        return None;
    }
    let img = image::open(source).ok()?;
    let (w, h) = (img.width(), img.height());
    let buf = if max_edge > 0 && w.max(h) > max_edge {
        img.resize(max_edge, max_edge, image::imageops::FilterType::Triangle)
            .into_rgba8()
    } else {
        img.into_rgba8()
    };
    let (width, height) = buf.dimensions();
    if width == 0 || height == 0 || width > MAX_CACHE_EDGE || height > MAX_CACHE_EDGE {
        return None;
    }
    let rgba = buf.into_raw();
    let accents = accents(&rgba, width, height);
    Some(CachedArt {
        width,
        height,
        rgba,
        accents,
    })
}

pub fn is_cached(source: &str, target: u32) -> bool {
    !source.trim().is_empty()
        && !is_unsafe_network_path(source)
        && has_valid_entry(&key_path(source, target))
}

/// Precompute cache key so a caller checking cache presence doesn't stat twice.
pub fn cache_key(source: &str, target: u32) -> Option<PathBuf> {
    if source.trim().is_empty() || is_unsafe_network_path(source) {
        return None;
    }
    Some(key_path(source, target))
}

/// Reuse one metadata lookup when trying several existing preview sizes.
pub fn preview_keys<'a>(source: &'a str, targets: &'a [u32]) -> impl Iterator<Item = PathBuf> + 'a {
    let dir = config::art_cache_dir();
    let stamp = (!source.trim().is_empty() && !is_unsafe_network_path(source))
        .then(|| source_stamp(source));
    targets
        .iter()
        .filter_map(move |&edge| stamp.map(|t| key_from_stamp(&dir, source, edge, t)))
}

pub fn ensure(source: &str, target: u32) -> Option<CachedArt> {
    ensure_at(&cache_key(source, target)?, source, target)
}

pub fn ensure_at(key: &Path, source: &str, target: u32) -> Option<CachedArt> {
    if let Some((art, modified)) = read_entry(key, target, read_vec) {
        touch_if_stale(key, modified);
        return Some(art);
    }
    decode_and_store(key, source, target)
}

/// Cache hits go straight into the caller's final pixel allocation. On a
/// miss the decoder owns the pixels until the cache write is complete.
pub fn ensure_into<T>(
    source: &str,
    target: u32,
    mut read: impl FnMut(u32, u32, &mut dyn Read) -> Option<T>,
) -> Option<(T, Option<AccentPair>)> {
    let key = cache_key(source, target)?;
    if let Some((result, modified)) = read_entry(&key, target, |info, f| {
        Some((read(info.width, info.height, f)?, info.accents))
    }) {
        touch_if_stale(&key, modified);
        return Some(result);
    }
    let art = decode_and_store(&key, source, target)?;
    Some((
        read(art.width, art.height, &mut art.rgba.as_slice())?,
        art.accents,
    ))
}

fn decode_and_store(key: &Path, source: &str, target: u32) -> Option<CachedArt> {
    let art = decode_rgba(source, target)?;
    write_raw(key, &art);
    // Attract mode and imports can add art indefinitely between restarts.
    // Amortize directory scans across 64 MiB of new decodes. Only maintain
    // our cache, never an arbitrary directory passed to ensure_at.
    let dir = config::art_cache_dir();
    if key.parent() == Some(dir.as_path()) {
        schedule_sweep(dir, art.rgba.len() as u64);
    }
    Some(art)
}

fn schedule_sweep(dir: PathBuf, bytes: u64) {
    use std::sync::{mpsc, OnceLock};
    static NEW_BYTES: AtomicU64 = AtomicU64::new(0);
    static SWEEP: OnceLock<mpsc::SyncSender<PathBuf>> = OnceLock::new();
    const INTERVAL: u64 = 64 * 1024 * 1024;
    // Only the writer crossing a 64 MiB boundary schedules a scan.
    let before = NEW_BYTES.fetch_add(bytes, AtomicOrdering::Relaxed);
    if before / INTERVAL == before.wrapping_add(bytes) / INTERVAL {
        return;
    }
    // At most one scan running and one requested. A slow directory must
    // never block the interactive reader that crossed the threshold.
    let tx = SWEEP.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<PathBuf>(1);
        std::thread::spawn(move || {
            for dir in rx {
                sweep(&dir, None, CACHE_BUDGET_BYTES, &|| true);
            }
        });
        tx
    });
    let _ = tx.try_send(dir);
}

static PREWARM_GEN: AtomicU64 = AtomicU64::new(0);

/// One set of sources sharing a decode edge, for `prewarm`.
#[derive(Clone, Debug, Default)]
pub struct ArtGroup {
    /// Sources nearest the user first: decoding walks them in this order.
    pub sources: Vec<String>,
    pub target: u32,
    /// Only the first this many `sources` are decoded when missing; the rest
    /// only keep an entry they already have. 0 decodes nothing.
    pub decode_limit: usize,
    /// Kept over unpinned entries when the cache is over budget.
    pub pinned: bool,
}

/// On a worker thread: decode the missing entries among the first
/// `decode_limit` sources of each group (in order), then sweep the cache
/// directory. The sweep drops `.rgba` entries no group names, leftover `.bgra`
/// entries and orphaned `.tmp` files older than a minute, then evicts
/// least-recently-used entries (unpinned first) until the rest fit
/// `CACHE_BUDGET_BYTES`. A newer call cancels an older one still running.
pub fn prewarm(groups: Vec<ArtGroup>) {
    let snapshot = SystemTime::now();
    let my_gen = PREWARM_GEN.fetch_add(1, AtomicOrdering::AcqRel) + 1;
    let live = move || PREWARM_GEN.load(AtomicOrdering::Acquire) == my_gen;
    std::thread::spawn(move || {
        let dir = config::art_cache_dir();
        let Some(keep) = warm_groups(&dir, &groups, &live) else {
            return;
        };
        sweep(&dir, Some((&keep, snapshot)), CACHE_BUDGET_BYTES, &live);
    });
}

/// Decode the near end of each group into `dir` and collect every group's
/// cache file name, mapped to whether any group naming it is pinned. `None`
/// once superseded.
fn warm_groups(
    dir: &Path,
    groups: &[ArtGroup],
    live: &dyn Fn() -> bool,
) -> Option<HashMap<OsString, bool>> {
    let mut keep: HashMap<OsString, bool> = HashMap::new();
    for g in groups {
        for (i, s) in g.sources.iter().enumerate() {
            if !live() {
                return None;
            }
            if s.trim().is_empty() || is_unsafe_network_path(s) {
                continue;
            }
            let stamp = source_stamp(s);
            let key = key_from_stamp(dir, s, g.target, stamp);
            if g.pinned && g.target == COVER_MAX_EDGE {
                // A marquee thumbnail is another size of the same cover.
                // Preserve both variants without another source stat.
                for edge in GRID_EDGES {
                    if let Some(name) = key_from_stamp(dir, s, edge, stamp).file_name() {
                        keep.insert(name.to_os_string(), true);
                    }
                }
            }
            if let Some(name) = key.file_name() {
                *keep.entry(name.to_os_string()).or_insert(false) |= g.pinned;
            }
            if i < g.decode_limit && !has_valid_entry(&key) {
                let _ = ensure_at(&key, s, g.target);
            }
        }
    }
    Some(keep)
}

/// A kept `.rgba` entry as the budget pass sees it.
#[derive(Clone, Debug)]
struct Entry {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
    pinned: bool,
}

/// The entries to delete so the rest total at most `budget` bytes: unpinned
/// before pinned, least recently used first within each.
fn over_budget(mut entries: Vec<Entry>, budget: u64) -> Vec<PathBuf> {
    let mut total: u64 = entries.iter().map(|e| e.len).sum();
    if total <= budget {
        return Vec::new();
    }
    entries.sort_by_key(|e| (e.pinned, e.modified));
    let mut out = Vec::new();
    for e in entries {
        if total <= budget {
            break;
        }
        total = total.saturating_sub(e.len);
        out.push(e.path);
    }
    out
}

fn sweep(
    dir: &Path,
    snapshot: Option<(&HashMap<OsString, bool>, SystemTime)>,
    budget: u64,
    live: &dyn Fn() -> bool,
) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut kept = Vec::new();
    for e in rd.flatten() {
        if !live() {
            return;
        }
        let p = e.path();
        let ext = p.extension();
        let is_rgba = ext.is_some_and(|x| x == "rgba");
        let is_legacy_bgra = ext.is_some_and(|x| x == "bgra");
        let meta = e.metadata().ok();
        let modified = meta.as_ref().and_then(|m| m.modified().ok());
        let stale_tmp = ext.is_some_and(|x| x == TMP_EXT)
            && modified
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > Duration::from_secs(60));
        if is_rgba {
            let len = meta.map_or(0, |m| m.len());
            // Only remove unreferenced files older than the library snapshot.
            // During normal use preserve small covers over large backdrops.
            let pinned = match snapshot {
                Some((keep, before)) if modified.is_some_and(|t| t < before) => {
                    keep.get(&e.file_name()).copied()
                }
                _ => Some(len <= u64::from(COVER_MAX_EDGE).pow(2) * 4 + HEADER_LEN as u64),
            };
            match pinned {
                Some(pinned) => kept.push(Entry {
                    path: p,
                    len,
                    modified: modified.unwrap_or(UNIX_EPOCH),
                    pinned,
                }),
                None => {
                    let _ = fs::remove_file(p);
                }
            }
        } else if is_legacy_bgra || stale_tmp {
            let _ = fs::remove_file(p);
        }
    }
    for p in over_budget(kept, budget) {
        if !live() {
            return;
        }
        let _ = fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "marquee-artcache-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        dir.join("entry.rgba")
    }

    #[test]
    fn round_trips_rgba_accents_and_leaves_no_temp_file() {
        let p = scratch("roundtrip");
        let rgba: Vec<u8> = (0u8..24).collect();
        let art = CachedArt {
            width: 3,
            height: 2,
            rgba: rgba.clone(),
            accents: Some(((250, 80, 90), (255, 160, 70))),
        };
        write_raw(&p, &art);
        write_raw(&p, &art);
        let back = read_raw(&p).expect("entry reads back");
        assert_eq!(back, art);
        assert!(has_valid_entry(&p));

        let no_accent = CachedArt {
            width: 2,
            height: 2,
            rgba: vec![128; 16],
            accents: None,
        };
        write_raw(&p, &no_accent);
        assert_eq!(read_raw(&p).as_ref(), Some(&no_accent));

        let dir = p.parent().unwrap();
        let names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names, vec![OsString::from("entry.rgba")]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn direct_read_checks_requested_edge_before_allocating() {
        let p = scratch("direct");
        let art = CachedArt {
            width: 3,
            height: 2,
            rgba: (0..24).collect(),
            accents: None,
        };
        write_raw(&p, &art);
        assert!(read_entry::<()>(&p, 2, |_, _| panic!("oversized read")).is_none());
        let (pixels, _) = read_entry(&p, 3, |header, f| {
            assert_eq!(header.pixel_bytes, 24);
            let mut out = [0; 24];
            f.read_exact(&mut out).ok()?;
            Some(out)
        })
        .unwrap();
        assert_eq!(pixels.as_slice(), art.rgba.as_slice());
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn rejects_invalid_magic_flags_and_mismatched_size() {
        let p = scratch("torn");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]);
        bytes.extend_from_slice(&[0u8; 15]); // one byte short of 2x2 BGRA
        fs::write(&p, &bytes).unwrap();
        assert!(read_raw(&p).is_none());

        bytes.extend_from_slice(&[0u8; 2]); // one byte long
        fs::write(&p, &bytes).unwrap();
        assert!(read_raw(&p).is_none());

        // Legacy RGBA file (wrong magic) is rejected cleanly.
        bytes[0..4].copy_from_slice(b"OLD1");
        bytes.pop();
        fs::write(&p, &bytes).unwrap();
        assert!(read_raw(&p).is_none());

        // Bogus accent flag byte.
        bytes[0..4].copy_from_slice(MAGIC);
        bytes[12] = 2;
        fs::write(&p, &bytes).unwrap();
        assert!(read_raw(&p).is_none());

        let mut huge = Vec::new();
        huge.extend_from_slice(MAGIC);
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        huge.extend_from_slice(&[0u8; 8]);
        fs::write(&p, &huge).unwrap();
        assert!(read_raw(&p).is_none());

        fs::write(&p, [1u8, 2, 3]).unwrap();
        assert!(read_raw(&p).is_none());
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    fn entry(name: &str, len: u64, age_secs: u64, pinned: bool) -> Entry {
        Entry {
            path: PathBuf::from(name),
            len,
            modified: UNIX_EPOCH + Duration::from_secs(1_000_000 - age_secs),
            pinned,
        }
    }

    #[test]
    fn under_budget_evicts_nothing() {
        let entries = vec![entry("a", 10, 5, false), entry("b", 10, 1, true)];
        assert!(over_budget(entries, 20).is_empty());
        assert!(over_budget(Vec::new(), 0).is_empty());
    }

    #[test]
    fn over_budget_evicts_unpinned_oldest_first_then_pinned() {
        let entries = vec![
            entry("cover-old", 10, 900, true),
            entry("banner-new", 10, 10, false),
            entry("banner-old", 10, 500, false),
            entry("cover-new", 10, 20, true),
        ];
        // 40 bytes against a 25-byte budget: two unpinned go, oldest first.
        assert_eq!(
            over_budget(entries.clone(), 25),
            vec![PathBuf::from("banner-old"), PathBuf::from("banner-new")]
        );
        // Still over with every unpinned gone: the oldest pinned goes next.
        assert_eq!(
            over_budget(entries, 10),
            vec![
                PathBuf::from("banner-old"),
                PathBuf::from("banner-new"),
                PathBuf::from("cover-old"),
            ]
        );
    }

    fn set_age(p: &Path, age: Duration) {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(SystemTime::now() - age)
            .unwrap();
    }

    #[test]
    fn sweep_keeps_named_entries_and_bounds_the_rest() {
        let dir = scratch("sweep").parent().unwrap().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, age: u64| {
            let p = dir.join(name);
            fs::write(&p, [0u8; 100]).unwrap();
            set_age(&p, Duration::from_secs(age));
        };
        put("cover.rgba", 5000);
        put("near-banner.rgba", 10);
        put("far-banner.rgba", 3000);
        put("second-screen.rgba", 20);
        put("unknown.rgba", 1);
        put("legacy.bgra", 1);
        put("orphan.tmp", 120);
        put("fresh.tmp", 0);

        let keep: HashMap<OsString, bool> = [
            ("cover.rgba", true),
            ("near-banner.rgba", false),
            ("far-banner.rgba", false),
            ("second-screen.rgba", false),
        ]
        .into_iter()
        .map(|(n, pinned)| (OsString::from(n), pinned))
        .collect();
        let snapshot = SystemTime::now() - Duration::from_millis(500);
        put("import.rgba", 0);
        sweep(&dir, Some((&keep, snapshot)), 400, &|| true);

        let mut names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        // The oldest unpinned banner made room; the older pinned cover stayed.
        assert_eq!(
            names,
            vec![
                "cover.rgba",
                "fresh.tmp",
                "import.rgba",
                "near-banner.rgba",
                "second-screen.rgba"
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn superseded_sweep_deletes_nothing() {
        let dir = scratch("superseded").parent().unwrap().to_path_buf();
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("unknown.rgba"), [0u8; 4]).unwrap();
        sweep(&dir, None, 0, &|| false);
        assert!(dir.join("unknown.rgba").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hits_refresh_a_stale_mtime_for_lru() {
        let p = scratch("touch");
        let art = CachedArt {
            width: 1,
            height: 1,
            rgba: vec![1, 2, 3, 4],
            accents: None,
        };
        write_raw(&p, &art);
        set_age(&p, TOUCH_AFTER + Duration::from_secs(600));
        assert_eq!(ensure_at(&p, "", 0), Some(art.clone()));
        let age = fs::metadata(&p).unwrap().modified().unwrap().elapsed();
        assert!(age.is_ok_and(|a| a < Duration::from_secs(300)));

        // A recent entry is left alone: no write per read.
        set_age(&p, Duration::from_secs(5));
        let recent = fs::metadata(&p).unwrap().modified().unwrap();
        assert_eq!(ensure_at(&p, "", 0), Some(art));
        assert_eq!(fs::metadata(&p).unwrap().modified().unwrap(), recent);
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn warm_groups_decodes_only_the_near_end() {
        let dir = scratch("warm").parent().unwrap().to_path_buf();
        let cache = dir.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let srcs: Vec<String> = (0..3u8)
            .map(|i| {
                let p = dir.join(format!("src{i}.png"));
                image::RgbaImage::from_pixel(4, 4, image::Rgba([i * 40, 90, 200, 255]))
                    .save(&p)
                    .unwrap();
                p.to_string_lossy().into_owned()
            })
            .collect();
        let keys: Vec<PathBuf> = srcs.iter().map(|s| key_in(&cache, s, 64)).collect();
        let groups = vec![
            ArtGroup {
                sources: srcs.clone(),
                target: 64,
                decode_limit: 1,
                pinned: false,
            },
            ArtGroup {
                sources: vec![srcs[2].clone(), String::new()],
                target: 64,
                decode_limit: 0,
                pinned: true,
            },
        ];
        let keep = warm_groups(&cache, &groups, &|| true).unwrap();
        assert!(has_valid_entry(&keys[0]));
        assert!(!has_valid_entry(&keys[1]));
        assert!(!has_valid_entry(&keys[2]));
        assert_eq!(keep.len(), 3);
        let name = |k: &PathBuf| k.file_name().unwrap().to_os_string();
        assert_eq!(keep.get(&name(&keys[1])), Some(&false));
        // Named by an unpinned and a pinned group: pinned wins.
        assert_eq!(keep.get(&name(&keys[2])), Some(&true));
        let covers = [ArtGroup {
            sources: vec![srcs[0].clone()],
            target: COVER_MAX_EDGE,
            decode_limit: 0,
            pinned: true,
        }];
        let variants = warm_groups(&cache, &covers, &|| true).unwrap();
        for edge in GRID_EDGES {
            let key = key_in(&cache, &srcs[0], edge);
            assert_eq!(variants.get(&name(&key)), Some(&true));
            assert!(!key.exists());
        }
        assert!(warm_groups(&cache, &groups, &|| false).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_network_paths_and_oversized_dimensions() {
        assert!(is_unsafe_network_path(r"\\attacker\share\cover.png"));
        assert!(is_unsafe_network_path("//attacker/share/cover.png"));
        assert!(!is_unsafe_network_path("covers/local.png"));
        assert!(cache_key(r"\\attacker\share\cover.png", 512).is_none());

        let p = scratch("oversized");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&(MAX_CACHE_EDGE + 1).to_le_bytes());
        bytes.extend_from_slice(&1u32.to_le_bytes());
        bytes.extend_from_slice(&[0u8; 8]);
        bytes.extend_from_slice(&vec![0u8; (MAX_CACHE_EDGE as usize + 1) * 4]);
        fs::write(&p, &bytes).unwrap();
        assert!(read_raw(&p).is_none());
        let _ = fs::remove_dir_all(p.parent().unwrap());
    }
}
