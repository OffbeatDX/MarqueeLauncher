use crate::config::{self, GameEntry};
use std::io::{Cursor, Read};
use std::path::Path;

const REPO: &str = "spice2x/spice2x.github.io";
const REQUIRED_EXES: [&str; 3] = ["spice.exe", "spice64.exe", "spicecfg.exe"];
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
const MAX_PREALLOC: u64 = 4 * 1024 * 1024;
const MAX_EXE_BYTES: u64 = 64 * 1024 * 1024;

// Write bytes to `path` durably (temp file + fsync + rename, via the shared
// routine), so a power cut can't leave a half-written `spice64.exe` in the
// cache or a game folder. Keep callers ordering the version marker
// (`spicever.txt`) last so a partial run re-downloads.
use marquee_asio_shared::atomic_write;

fn read_capped(
    mut reader: impl Read,
    total: u64,
    max: u64,
    progress: impl Fn(f64),
) -> Result<Vec<u8>, String> {
    let mut buf: Vec<u8> = Vec::with_capacity(total.min(max).min(MAX_PREALLOC) as usize);
    let mut chunk = [0u8; 65536];
    let mut done: u64 = 0;
    progress(0.0);
    loop {
        let n = reader.read(&mut chunk).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        done += n as u64;
        if done > max {
            return Err(format!("download exceeded size limit ({max} bytes)"));
        }
        buf.extend_from_slice(&chunk[..n]);
        if total > 0 {
            progress(done as f64 * 100.0 / total as f64);
        }
    }
    progress(100.0);
    Ok(buf)
}

pub fn sync_spice(folder: &Path) -> Result<bool, String> {
    sync_spice_with(folder, None)
}

fn load_cached_exes(cache: &Path) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let mut out = Vec::with_capacity(REQUIRED_EXES.len());
    for name in REQUIRED_EXES {
        let src = cache.join(name);
        if src.exists() {
            out.push((name, std::fs::read(&src).map_err(|e| e.to_string())?));
        }
    }
    Ok(out)
}

fn sync_spice_with(
    folder: &Path,
    preloaded: Option<&[(&'static str, Vec<u8>)]>,
) -> Result<bool, String> {
    let Some(version) = config::cache_version() else {
        return Ok(false);
    };
    if !folder.is_dir() {
        return Err(format!("Folder not found: {}", folder.display()));
    }
    let folder_ver = std::fs::read_to_string(folder.join("spicever.txt"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    let missing = REQUIRED_EXES.iter().any(|n| !folder.join(n).exists());
    if folder_ver.eq_ignore_ascii_case(&version) && !missing {
        return Ok(false);
    }
    let owned;
    let exes = match preloaded {
        Some(p) => p,
        None => {
            owned = load_cached_exes(&config::cache_dir())?;
            &owned
        }
    };
    let mut copied = 0;
    for (name, bytes) in exes {
        atomic_write(&folder.join(name), bytes).map_err(|e| e.to_string())?;
        copied += 1;
    }
    if copied > 0 {
        atomic_write(&folder.join("spicever.txt"), version.as_bytes())
            .map_err(|e| e.to_string())?;
    }
    Ok(copied > 0)
}

pub fn sync_all_spice(games: &[GameEntry]) -> (usize, Vec<String>) {
    let mut updated = 0;
    let mut errors = Vec::new();
    let mut cached: Option<Vec<(&'static str, Vec<u8>)>> = None;
    for g in games {
        if !g.is_spice() || !g.auto_update || g.folder.trim().is_empty() {
            continue;
        }
        if cached.is_none() {
            match load_cached_exes(&config::cache_dir()) {
                Ok(exes) => cached = Some(exes),
                Err(e) => {
                    errors.push(format!("{}: {e}", g.name));
                    continue;
                }
            }
        }
        match sync_spice_with(Path::new(&g.folder), cached.as_deref()) {
            Ok(true) => updated += 1,
            Ok(false) => {}
            Err(e) => errors.push(format!("{}: {e}", g.name)),
        }
    }
    (updated, errors)
}

fn is_trusted_release_url(url: &str) -> bool {
    let prefix = format!("https://github.com/{REPO}/releases/download/");
    url.starts_with(&prefix)
        && url.to_ascii_lowercase().ends_with(".zip")
        && !url.contains('@')
        && !url.contains("..")
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn pick_zip_asset(release: &serde_json::Value) -> Option<(String, Option<String>)> {
    let assets = release.get("assets").and_then(|a| a.as_array())?;
    let mut fallback: Option<(String, Option<String>)> = None;
    let mut preferred: Option<(String, Option<String>)> = None;
    for asset in assets {
        let Some(url) = asset.get("browser_download_url").and_then(|u| u.as_str()) else {
            continue;
        };
        if !is_trusted_release_url(url) {
            continue;
        }
        let digest = asset
            .get("digest")
            .and_then(|d| d.as_str())
            .map(str::to_string);
        if fallback.is_none() {
            fallback = Some((url.to_string(), digest.clone()));
        }
        let stem = Path::new(url)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        if !stem.to_ascii_lowercase().ends_with("-full") {
            preferred = Some((url.to_string(), digest));
            break;
        }
    }
    preferred.or(fallback)
}

/// Check the download against the release asset's digest. No digest at all
/// (releases from before GitHub published them) passes with a warning from the
/// caller; a digest we can't check is an error, not a silent pass.
fn verify_digest(buf: &[u8], digest: Option<&str>) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    let Some(digest) = digest else {
        return Ok(());
    };
    let want = match digest.split_once(':') {
        Some((algo, hex)) if algo.eq_ignore_ascii_case("sha256") => hex,
        _ => return Err(format!("unsupported checksum format: {digest}")),
    };
    let got = Sha256::digest(buf);
    let got_hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
    if got_hex.eq_ignore_ascii_case(want) {
        Ok(())
    } else {
        Err(format!(
            "checksum mismatch (download corrupt or tampered): expected {want}, got {got_hex}"
        ))
    }
}

pub fn update_spice(
    include_pre_releases: bool,
    log: impl Fn(String),
    progress: impl Fn(f64),
) -> Result<bool, String> {
    let cache = config::cache_dir();
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let root = cache.as_path();

    log(if include_pre_releases {
        "Checking for spice2x updates (including pre-releases)...".into()
    } else {
        "Checking for spice2x updates (stable only)...".into()
    });

    // The body budget covers the whole ~50 MB zip, not a single read.
    let agent = crate::http::agent(15, 60, 900);

    let api = if include_pre_releases {
        format!("https://api.github.com/repos/{REPO}/releases")
    } else {
        format!("https://api.github.com/repos/{REPO}/releases/latest")
    };

    let body = agent
        .get(&api)
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_to_string()
        .map_err(|e| e.to_string())?;

    let json: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
    let (zip_url, digest) = if include_pre_releases {
        // Newest first; skip a release whose assets aren't up yet.
        json.as_array()
            .and_then(|a| a.iter().find_map(pick_zip_asset))
            .ok_or("No release with a zip asset found.")?
    } else {
        pick_zip_asset(&json).ok_or("No zip asset found in the latest release.")?
    };

    let latest_ver = Path::new(&zip_url)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let current_ver = config::cache_version().unwrap_or_default();
    let missing: Vec<&str> = REQUIRED_EXES
        .iter()
        .copied()
        .filter(|n| !root.join(n).exists())
        .collect();
    let up_to_date = current_ver.eq_ignore_ascii_case(&latest_ver);

    if up_to_date && missing.is_empty() {
        log(format!("spice2x is up to date ({current_ver})."));
        return Ok(false);
    }
    if up_to_date {
        log(format!(
            "{current_ver} is current, but {} missing — re-downloading.",
            missing.join(", ")
        ));
    } else {
        let from = if current_ver.is_empty() {
            "(none)"
        } else {
            &current_ver
        };
        log(format!("Updating spice2x: {from} -> {latest_ver}"));
    }

    log(format!(
        "Downloading {} ...",
        Path::new(&zip_url)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("")
    ));
    let resp = agent.get(&zip_url).call().map_err(|e| e.to_string())?;
    let total: u64 = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let buf = read_capped(
        resp.into_body().into_reader(),
        total,
        MAX_DOWNLOAD,
        &progress,
    )?;

    verify_digest(&buf, digest.as_deref())?;
    if digest.is_some() {
        log("Checksum verified.".into());
    } else {
        log(
            "Warning: release has no sha256 digest — installed without integrity verification."
                .into(),
        );
    }

    log("Extracting...".into());
    let files = extract_required(buf)?;
    for (name, bytes) in REQUIRED_EXES.iter().zip(&files) {
        atomic_write(&root.join(name), bytes).map_err(|e| e.to_string())?;
        log(format!("  cached {name}"));
    }

    atomic_write(&root.join("spicever.txt"), latest_ver.as_bytes()).map_err(|e| e.to_string())?;
    log(format!("spice2x updated to {latest_ver}."));
    Ok(true)
}

/// Pull every `REQUIRED_EXES` entry out of the release zip, or fail without
/// touching the cache. Caching a partial set would stamp the new version over a
/// mix of old and new binaries, and `sync_spice` would then copy that mix into
/// every game folder. The shallowest match wins, so a same-named exe in a
/// subfolder can't shadow the real one.
fn extract_required(buf: Vec<u8>) -> Result<Vec<Vec<u8>>, String> {
    extract_required_with_limit(buf, MAX_EXE_BYTES)
}

fn extract_required_with_limit(buf: Vec<u8>, max_exe_bytes: u64) -> Result<Vec<Vec<u8>>, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(buf)).map_err(|e| e.to_string())?;
    let mut best: [Option<(usize, usize)>; REQUIRED_EXES.len()] = [None; REQUIRED_EXES.len()];
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        let Some(base) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let Some(slot) = REQUIRED_EXES
            .iter()
            .position(|n| n.eq_ignore_ascii_case(&base))
        else {
            continue;
        };
        let depth = path.components().count();
        if best[slot].is_none_or(|(d, _)| depth < d) {
            best[slot] = Some((depth, i));
        }
    }
    let mut out = Vec::with_capacity(REQUIRED_EXES.len());
    for (name, found) in REQUIRED_EXES.iter().zip(best) {
        let (_, i) = found.ok_or_else(|| format!("release zip has no {name}; cache left as is"))?;
        let mut bytes = Vec::new();
        archive
            .by_index(i)
            .and_then(|e| {
                e.take(max_exe_bytes + 1)
                    .read_to_end(&mut bytes)
                    .map_err(Into::into)
            })
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > max_exe_bytes {
            return Err(format!(
                "{name} in release zip exceeds {max_exe_bytes} byte limit"
            ));
        }
        out.push(bytes);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn picked_url(r: &serde_json::Value) -> Option<String> {
        pick_zip_asset(r).map(|(u, _)| u)
    }

    #[test]
    fn sync_all_spice_collects_errors() {
        // `sync_spice` short-circuits to Ok(false) when there's no cached spice
        // version, so seed one in the (test-isolated) cache dir; otherwise this
        // test would silently depend on a real spice cache in the user's config.
        let cache = config::cache_dir();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("spicever.txt"), "2024-01-01").unwrap();

        let games = vec![GameEntry {
            name: "Bad".into(),
            folder: "Z:/no/such/folder".into(),
            ..GameEntry::default()
        }];
        let (updated, errors) = sync_all_spice(&games);
        assert_eq!(updated, 0);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].contains("Bad"));
    }

    #[test]
    fn prefers_plain_zip_over_full() {
        let r = json!({"assets": [
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01-full.zip"},
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01.zip"},
        ]});
        assert_eq!(
            picked_url(&r).as_deref(),
            Some("https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01.zip")
        );
    }

    #[test]
    fn falls_back_to_full_when_only_zip() {
        let r = json!({"assets": [
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/notes.txt"},
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01-full.zip"},
        ]});
        assert_eq!(
            picked_url(&r).as_deref(),
            Some("https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01-full.zip")
        );
    }

    #[test]
    fn none_when_no_zip_asset() {
        let r = json!({"assets": [{"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/readme.md"}]});
        assert_eq!(pick_zip_asset(&r), None);
        assert_eq!(pick_zip_asset(&json!({})), None);
    }

    #[test]
    fn picks_up_asset_digest() {
        let r = json!({"assets": [
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01.zip", "digest": "sha256:abc123"},
        ]});
        assert_eq!(
            pick_zip_asset(&r),
            Some((
                "https://github.com/spice2x/spice2x.github.io/releases/download/24-01-01/spice2x-24-01-01.zip".into(),
                Some("sha256:abc123".into())
            ))
        );
    }

    #[test]
    fn verify_digest_matches_mismatches_and_skips() {
        let empty = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert!(verify_digest(&[], Some(empty)).is_ok());
        assert!(verify_digest(b"tampered", Some(empty)).is_err());
        assert!(verify_digest(&[], Some(&empty.to_uppercase())).is_ok());
        assert!(verify_digest(b"anything", None).is_ok());
        assert!(verify_digest(b"anything", Some("md5:whatever")).is_err());
        assert!(verify_digest(b"anything", Some("")).is_err());
    }

    fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, bytes) in entries {
            w.start_file(*name, opts).unwrap();
            w.write_all(bytes).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    #[test]
    fn extract_refuses_a_partial_release() {
        let z = zip_of(&[("spice.exe", b"a"), ("spice64.exe", b"b")]);
        let err = extract_required(z).unwrap_err();
        assert!(err.contains("spicecfg.exe"), "{err}");
    }

    #[test]
    fn extract_prefers_the_shallowest_match() {
        let z = zip_of(&[
            ("extras/tools/spice64.exe", b"wrong"),
            ("spice2x/spice.exe", b"a"),
            ("spice2x/spice64.exe", b"b"),
            ("spice2x/SPICECFG.EXE", b"c"),
        ]);
        let files = extract_required(z).unwrap();
        assert_eq!(files, vec![b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    }

    #[test]
    fn read_capped_reads_within_limit() {
        let data = vec![7u8; 50];
        let out = read_capped(Cursor::new(data.clone()), 50, 100, |_| {}).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn read_capped_errors_past_max() {
        let data = vec![0u8; 1000];
        let res = read_capped(Cursor::new(data), 1000, 100, |_| {});
        assert!(res.is_err());
    }

    #[test]
    fn read_capped_ignores_lying_content_length() {
        let data = vec![1u8; 10];
        let out = read_capped(Cursor::new(data), u64::MAX, MAX_DOWNLOAD, |_| {}).unwrap();
        assert_eq!(out.len(), 10);
    }

    #[test]
    fn rejects_untrusted_or_empty_digest_assets() {
        let r = json!({"assets": [
            {"browser_download_url": "http://github.com/spice2x/spice2x.github.io/releases/download/1/a.zip"},
            {"browser_download_url": "https://evil.example/a.zip"},
            {"browser_download_url": "https://github.com/other/repo/releases/download/1/a.zip"},
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/1/a.zip?x=@evil"},
        ]});
        assert_eq!(pick_zip_asset(&r), None);

        let r2 = json!({"assets": [
            {"browser_download_url": "https://github.com/spice2x/spice2x.github.io/releases/download/1/spice.zip", "digest": ""},
        ]});
        let (_, digest) = pick_zip_asset(&r2).unwrap();
        assert_eq!(digest.as_deref(), Some(""));
        assert!(verify_digest(b"abc", digest.as_deref()).is_err());
    }

    #[test]
    fn extract_rejects_oversized_entry() {
        let z = zip_of(&[
            ("spice.exe", &[0u8; 32]),
            ("spice64.exe", b"b"),
            ("spicecfg.exe", b"c"),
        ]);
        let err = extract_required_with_limit(z, 16).unwrap_err();
        assert!(err.contains("exceeds 16 byte limit"), "{err}");
    }
}
