//! Upgraded `MRG1` disk art cache storing straight RGBA8 pixels (native Slint
//! `Rgba8Pixel` layout) paired with precomputed accent colors so cache hits
//! load in a single read with zero channel swizzling or palette re-scans.

use crate::config;
use crate::palette::{accents, Rgb};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, UNIX_EPOCH};

pub const MAX_CACHE_EDGE: u32 = 8192;
pub const COVER_MAX_EDGE: u32 = 512;
pub const BANNER_MAX_EDGE: u32 = 1600;

const MAGIC: &[u8; 4] = b"MRG1";
const HEADER_LEN: usize = 20;
const TMP_EXT: &str = "tmp";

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
    let mtime = fs::metadata(source)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(source.as_bytes());
    h.update(mtime.to_le_bytes());
    h.update(target.to_le_bytes());
    let digest: [u8; 32] = h.finalize().into();
    let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
    config::art_cache_dir().join(format!("{hex}.rgba"))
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
    let mut f = fs::File::open(p).ok()?;
    let len = f.metadata().ok()?.len();
    let mut header = [0u8; HEADER_LEN];
    f.read_exact(&mut header).ok()?;
    let HeaderInfo {
        width,
        height,
        accents,
        pixel_bytes,
    } = parse_header(&header, len)?;
    let mut rgba = vec![0u8; pixel_bytes];
    f.read_exact(&mut rgba).ok()?;
    Some(CachedArt {
        width,
        height,
        rgba,
        accents,
    })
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

pub fn ensure(source: &str, target: u32) -> Option<CachedArt> {
    ensure_at(&cache_key(source, target)?, source, target)
}

pub fn ensure_at(key: &Path, source: &str, target: u32) -> Option<CachedArt> {
    if let Some(art) = read_raw(key) {
        return Some(art);
    }
    let art = decode_rgba(source, target)?;
    write_raw(key, &art);
    Some(art)
}

static PREWARM_GEN: AtomicU64 = AtomicU64::new(0);

/// Decode every `(sources, target)` group into the `.rgba` cache on a worker
/// thread, then evict unused `.rgba` entries, leftover `.bgra` entries, and
/// orphaned `.tmp` files older than a minute.
pub fn prewarm(groups: Vec<(Vec<String>, u32)>) {
    let my_gen = PREWARM_GEN.fetch_add(1, AtomicOrdering::AcqRel) + 1;
    std::thread::spawn(move || {
        let mut valid: HashSet<OsString> = HashSet::new();
        for (sources, target) in &groups {
            for s in sources {
                if PREWARM_GEN.load(AtomicOrdering::Acquire) != my_gen {
                    return;
                }
                if s.trim().is_empty() || is_unsafe_network_path(s) {
                    continue;
                }
                let key = key_path(s, *target);
                if let Some(name) = key.file_name() {
                    valid.insert(name.to_os_string());
                }
                if !has_valid_entry(&key) {
                    let _ = ensure_at(&key, s, *target);
                }
            }
        }
        if PREWARM_GEN.load(AtomicOrdering::Acquire) != my_gen {
            return;
        }
        if let Ok(rd) = fs::read_dir(config::art_cache_dir()) {
            for e in rd.flatten() {
                if PREWARM_GEN.load(AtomicOrdering::Acquire) != my_gen {
                    return;
                }
                let p = e.path();
                let ext = p.extension();
                let is_rgba = ext.is_some_and(|x| x == "rgba");
                let is_legacy_bgra = ext.is_some_and(|x| x == "bgra");
                let stale_tmp = ext.is_some_and(|x| x == TMP_EXT)
                    && e.metadata()
                        .and_then(|m| m.modified())
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(60));
                if (is_rgba && !valid.contains(&e.file_name())) || is_legacy_bgra || stale_tmp {
                    let _ = fs::remove_file(p);
                }
            }
        }
    });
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
