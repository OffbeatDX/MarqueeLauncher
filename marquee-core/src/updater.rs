use crate::config::{self, GameEntry};
use std::fs;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const REPO: &str = "spice2x/spice2x.github.io";
const REQUIRED_EXES: [&str; 3] = ["spice.exe", "spice64.exe", "spicecfg.exe"];
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
const MAX_PREALLOC: u64 = 4 * 1024 * 1024;
const MAX_EXE_BYTES: u64 = 64 * 1024 * 1024;

const VERSION: &str = "spicever.txt";
type Executables = [Vec<u8>; REQUIRED_EXES.len()];

/// Write every required executable atomically, then update `spicever.txt` last.
/// An interrupted install leaves the old version stamp so the next launch retries.
fn install_release(root: &Path, version: &str, files: &Executables) -> Result<(), String> {
    if version.trim().is_empty() || files.iter().any(|b| !valid_size(b.len() as u64)) {
        return Err("Invalid or incomplete spice2x release".into());
    }
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    for (name, bytes) in REQUIRED_EXES.into_iter().zip(files) {
        marquee_asio_shared::atomic_write(&root.join(name), bytes)
            .map_err(|e| format!("replacing {name}: {e}"))?;
    }
    marquee_asio_shared::atomic_write(&root.join(VERSION), version.as_bytes())
        .map_err(|e| format!("replacing {VERSION}: {e}"))
}

fn valid_size(size: u64) -> bool {
    (1..=MAX_EXE_BYTES).contains(&size)
}

fn valid_exe(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && valid_size(m.len()))
}

fn read_capped(
    mut reader: impl Read,
    total: u64,
    max: u64,
    update: &SpiceUpdate,
    progress: impl Fn(f64),
) -> Result<Vec<u8>, String> {
    let mut buf: Vec<u8> = Vec::with_capacity(total.min(max).min(MAX_PREALLOC) as usize);
    let mut chunk = [0u8; 65536];
    let mut done: u64 = 0;
    progress(0.0);
    loop {
        update.check_cancelled()?;
        let n = reader.read(&mut chunk).map_err(|e| e.to_string())?;
        update.check_cancelled()?;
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
    sync_spice_with(&config::cache_dir(), folder, &mut None)
}

fn load_cached_exes(cache: &Path) -> Result<Executables, String> {
    let mut files = Executables::default();
    for (name, bytes) in REQUIRED_EXES.into_iter().zip(&mut files) {
        let path = cache.join(name);
        if !valid_exe(&path) {
            return Err(format!("Missing or invalid {name} in spice2x cache"));
        }
        let file = fs::File::open(&path).map_err(|e| format!("Opening cached {name}: {e}"))?;
        let expected = file.metadata().map_err(|e| e.to_string())?.len();
        file.take(MAX_EXE_BYTES + 1)
            .read_to_end(bytes)
            .map_err(|e| format!("Reading cached {name}: {e}"))?;
        if !valid_size(expected) || bytes.len() as u64 != expected {
            return Err(format!("Invalid size for cached {name}"));
        }
    }
    Ok(files)
}

fn version_at(root: &Path) -> String {
    fs::read_to_string(root.join(VERSION))
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

fn sync_spice_with(
    cache: &Path,
    folder: &Path,
    cached: &mut Option<Result<Executables, String>>,
) -> Result<bool, String> {
    let version = version_at(cache);
    if version.is_empty() {
        return Ok(false);
    }
    if !folder.is_dir() {
        return Err(format!("Folder not found: {}", folder.display()));
    }
    if version_at(folder).eq_ignore_ascii_case(&version)
        && REQUIRED_EXES.iter().all(|n| valid_exe(&folder.join(n)))
    {
        return Ok(false);
    }
    let files = cached
        .get_or_insert_with(|| load_cached_exes(cache))
        .as_ref()
        .map_err(Clone::clone)?;
    install_release(folder, &version, files)?;
    Ok(true)
}

pub fn sync_all_spice(games: &[GameEntry]) -> (usize, Vec<String>) {
    sync_all_in(&config::cache_dir(), games)
}

fn sync_all_in(cache: &Path, games: &[GameEntry]) -> (usize, Vec<String>) {
    let mut updated = 0;
    let mut errors = Vec::new();
    let mut cached = None;
    for g in games {
        if !g.is_spice() || !g.auto_update || g.folder.trim().is_empty() {
            continue;
        }
        match sync_spice_with(cache, Path::new(&g.folder), &mut cached) {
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

const CHECK_INTERVAL: u64 = 6 * 60 * 60;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn check_file(pre: bool) -> &'static str {
    if pre {
        "checked-preview.json"
    } else {
        "checked-stable.json"
    }
}

// Both channels share one cache. A check from before a channel switch is
// useful only if it describes the complete release still on disk.
fn recently_checked(root: &Path, pre: bool, now: u64) -> bool {
    let Some((checked, version)) = fs::read(root.join(check_file(pre)))
        .ok()
        .and_then(|b| serde_json::from_slice::<(u64, String)>(&b).ok())
    else {
        return false;
    };
    now.checked_sub(checked)
        .is_some_and(|age| age < CHECK_INTERVAL)
        && !version.is_empty()
        && version == version_at(root)
        && REQUIRED_EXES.iter().all(|n| valid_exe(&root.join(n)))
}

fn record_check(root: &Path, pre: bool, version: &str, now: u64) {
    if let Err(e) =
        marquee_asio_shared::atomic_write_json(&root.join(check_file(pre)), &(now, version))
    {
        log::warn!("Failed to save spice2x check time: {e}");
    }
}

#[derive(Clone, Copy)]
pub enum SpiceProgress {
    Downloading(f64),
    Installing,
}

const CHECKING: u8 = 0;
const CANCELLED: u8 = 1;
const INSTALLING: u8 = 2;

/// One token per operation. Cancellation and the first write race for the
/// same transition. Once installation wins, finish deployment or rollback.
#[derive(Default)]
pub struct SpiceUpdate(AtomicU8);

impl SpiceUpdate {
    pub fn cancel(&self) -> bool {
        self.0
            .compare_exchange(CHECKING, CANCELLED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn check_cancelled(&self) -> Result<(), String> {
        if self.0.load(Ordering::Acquire) == CANCELLED {
            return Err("Update cancelled".into());
        }
        Ok(())
    }

    fn begin_install(&self, progress: &impl Fn(SpiceProgress)) -> Result<(), String> {
        self.0
            .compare_exchange(CHECKING, INSTALLING, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| "Update cancelled or already committed")?;
        progress(SpiceProgress::Installing);
        Ok(())
    }

    pub fn before_launch(
        &self,
        include_pre: bool,
        folder: &Path,
        progress: impl Fn(SpiceProgress),
    ) -> Result<(), String> {
        let cache = config::cache_dir();
        check_release(
            self,
            &cache,
            include_pre,
            true,
            config::append_log,
            progress,
        )?;
        sync_spice_with(&cache, folder, &mut None)?;
        Ok(())
    }

    pub fn manual(
        &self,
        include_pre: bool,
        games: &[GameEntry],
        progress: impl Fn(SpiceProgress),
    ) -> Result<ManualUpdate, String> {
        let cache = config::cache_dir();
        let changed = check_release(
            self,
            &cache,
            include_pre,
            false,
            config::append_log,
            progress,
        )?;
        let (synced, errors) = sync_all_in(&cache, games);
        Ok(ManualUpdate {
            changed,
            synced,
            errors,
        })
    }
}

pub struct ManualUpdate {
    pub changed: bool,
    pub synced: usize,
    pub errors: Vec<String>,
}

pub fn update_spice(
    include_pre_releases: bool,
    log: impl Fn(String),
    progress: impl Fn(f64),
) -> Result<bool, String> {
    check_release(
        &SpiceUpdate::default(),
        &config::cache_dir(),
        include_pre_releases,
        false,
        log,
        |event| {
            if let SpiceProgress::Downloading(p) = event {
                progress(p);
            }
        },
    )
}

fn check_release(
    update: &SpiceUpdate,
    root: &Path,
    include_pre_releases: bool,
    automatic: bool,
    log: impl Fn(String),
    progress: impl Fn(SpiceProgress),
) -> Result<bool, String> {
    update.check_cancelled()?;
    fs::create_dir_all(root).map_err(|e| e.to_string())?;
    if automatic && recently_checked(root, include_pre_releases, now_secs()) {
        update.begin_install(&progress)?;
        return Ok(false);
    }
    update.check_cancelled()?;

    log(if include_pre_releases {
        "Checking for spice2x updates (including pre-releases)...".into()
    } else {
        "Checking for spice2x updates (stable only)...".into()
    });

    let agent = if automatic {
        crate::http::agent(3, 5, 8)
    } else {
        crate::http::agent(15, 60, 60)
    };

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

    update.check_cancelled()?;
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
    update.check_cancelled()?;
    let current_ver = version_at(root);
    let missing: Vec<&str> = REQUIRED_EXES
        .iter()
        .copied()
        .filter(|n| !valid_exe(&root.join(n)))
        .collect();
    let up_to_date = current_ver.eq_ignore_ascii_case(&latest_ver);

    if up_to_date && missing.is_empty() {
        update.begin_install(&progress)?;
        record_check(root, include_pre_releases, &current_ver, now_secs());
        log(format!("spice2x is up to date ({current_ver})."));
        return Ok(false);
    }
    if up_to_date {
        log(format!(
            "{current_ver} is current, but {} missing or invalid — re-downloading.",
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
    update.check_cancelled()?;
    // The body budget covers the whole ~50 MB zip, not a single read.
    let agent = if automatic {
        crate::http::agent(3, 5, 90)
    } else {
        crate::http::agent(15, 60, 900)
    };
    let resp = agent.get(&zip_url).call().map_err(|e| e.to_string())?;
    update.check_cancelled()?;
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
        update,
        |p| progress(SpiceProgress::Downloading(p)),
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

    update.check_cancelled()?;
    log("Extracting...".into());
    let files = extract_required(buf)?;
    update.check_cancelled()?;
    update.begin_install(&progress)?;
    install_release(root, &latest_ver, &files)?;
    record_check(root, include_pre_releases, &latest_ver, now_secs());
    log(format!("spice2x updated to {latest_ver}."));
    Ok(true)
}

/// Pull every `REQUIRED_EXES` entry out of the release zip, or fail without
/// touching the cache. Caching a partial set would stamp the new version over a
/// mix of old and new binaries, and `sync_spice` would then copy that mix into
/// every game folder. The shallowest match wins, so a same-named exe in a
/// subfolder can't shadow the real one.
fn extract_required(buf: Vec<u8>) -> Result<Executables, String> {
    extract_required_with_limit(buf, MAX_EXE_BYTES)
}

fn extract_required_with_limit(buf: Vec<u8>, max_exe_bytes: u64) -> Result<Executables, String> {
    let mut archive = zip::ZipArchive::new(Cursor::new(buf)).map_err(|e| e.to_string())?;
    let mut best: [Option<(usize, usize)>; REQUIRED_EXES.len()] = [None; REQUIRED_EXES.len()];
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i).map_err(|e| e.to_string())?;
        if !entry.is_file() {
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
    let mut out = Executables::default();
    for ((name, found), bytes) in REQUIRED_EXES.iter().zip(best).zip(&mut out) {
        let (_, i) = found.ok_or_else(|| format!("release zip has no {name}; cache left as is"))?;
        let entry = archive.by_index(i).map_err(|e| e.to_string())?;
        let expected = entry.size();
        entry
            .take(max_exe_bytes + 1)
            .read_to_end(bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() as u64 > max_exe_bytes {
            return Err(format!(
                "{name} in release zip exceeds {max_exe_bytes} byte limit"
            ));
        }
        if bytes.is_empty() || bytes.len() as u64 != expected {
            return Err(format!("{name} in release zip is empty or truncated"));
        }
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

    fn test_dir() -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("marquee-spice-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        path
    }

    fn release(tag: &str) -> Executables {
        REQUIRED_EXES.map(|name| format!("{tag}-{name}").into_bytes())
    }

    fn seed(root: &Path, tag: &str) {
        for (name, bytes) in REQUIRED_EXES.into_iter().zip(release(tag)) {
            fs::write(root.join(name), bytes).unwrap();
        }
        fs::write(root.join(VERSION), tag).unwrap();
    }

    fn assert_release(root: &Path, tag: &str) {
        assert_eq!(version_at(root), tag);
        assert_eq!(load_cached_exes(root).unwrap(), release(tag));
    }

    #[test]
    fn checks_expire_and_require_the_same_complete_release_and_channel() {
        let root = test_dir();
        seed(&root, "stable");
        assert!(!recently_checked(&root, false, 100));
        record_check(&root, false, "stable", 100);
        assert!(recently_checked(&root, false, 100 + CHECK_INTERVAL - 1));
        assert!(!recently_checked(&root, false, 100 + CHECK_INTERVAL));
        assert!(!recently_checked(&root, false, 99));
        assert!(!recently_checked(&root, true, 100));
        seed(&root, "preview");
        record_check(&root, true, "preview", 101);
        assert!(!recently_checked(&root, false, 101));
        assert!(recently_checked(&root, true, 101));
        fs::write(root.join("spice.exe"), []).unwrap();
        assert!(!recently_checked(&root, true, 101));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fresh_check_skips_network_but_still_syncs_game() {
        let root = test_dir();
        let game = test_dir();
        seed(&root, "new");
        seed(&game, "old");
        record_check(&root, false, "new", now_secs());
        let job = SpiceUpdate::default();
        let changed = check_release(
            &job,
            &root,
            false,
            true,
            |_| panic!("unexpected network check"),
            |event| assert!(matches!(event, SpiceProgress::Installing)),
        )
        .unwrap();
        assert!(!changed);
        assert!(!job.cancel());
        assert!(sync_spice_with(&root, &game, &mut None).unwrap());
        assert_release(&game, "new");
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(game).unwrap();
    }

    #[test]
    fn cancel_during_download_blocks_commit_and_next_read() {
        let job = SpiceUpdate::default();
        let result = read_capped(
            Cursor::new(vec![1; 100_000]),
            100_000,
            MAX_DOWNLOAD,
            &job,
            |p| {
                assert!(p < 100.0);
                if p > 0.0 {
                    assert!(job.cancel());
                }
            },
        );
        assert!(result.unwrap_err().contains("cancelled"));
        assert!(job
            .begin_install(&|_| panic!("cancelled job started install"))
            .is_err());
    }

    #[test]
    fn sync_refuses_partial_or_empty_cache_then_installs_complete_release() {
        let cache = test_dir();
        let game = test_dir();
        seed(&cache, "new");
        seed(&game, "old");
        let last = cache.join("spicecfg.exe");
        fs::remove_file(&last).unwrap();
        assert!(sync_spice_with(&cache, &game, &mut None).is_err());
        assert_release(&game, "old");
        fs::write(&last, []).unwrap();
        assert!(sync_spice_with(&cache, &game, &mut None).is_err());
        assert_release(&game, "old");
        fs::write(last, b"new-spicecfg.exe").unwrap();
        assert!(sync_spice_with(&cache, &game, &mut None).unwrap());
        assert_release(&game, "new");
        fs::remove_dir_all(cache).unwrap();
        fs::remove_dir_all(game).unwrap();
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
            auto_update: true,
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
    fn extract_refuses_an_empty_executable() {
        let z = zip_of(&[
            ("spice.exe", b"a"),
            ("spice64.exe", b""),
            ("spicecfg.exe", b"c"),
        ]);
        let err = extract_required(z).unwrap_err();
        assert!(err.contains("spice64.exe"), "{err}");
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
        assert_eq!(files, [b"a".to_vec(), b"b".to_vec(), b"c".to_vec()]);
    }

    #[test]
    fn read_capped_reads_within_limit() {
        let data = vec![7u8; 50];
        let out = read_capped(
            Cursor::new(data.clone()),
            50,
            100,
            &SpiceUpdate::default(),
            |_| {},
        )
        .unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn read_capped_errors_past_max() {
        let data = vec![0u8; 1000];
        let res = read_capped(
            Cursor::new(data),
            1000,
            100,
            &SpiceUpdate::default(),
            |_| {},
        );
        assert!(res.is_err());
    }

    #[test]
    fn read_capped_ignores_lying_content_length() {
        let data = vec![1u8; 10];
        let out = read_capped(
            Cursor::new(data),
            u64::MAX,
            MAX_DOWNLOAD,
            &SpiceUpdate::default(),
            |_| {},
        )
        .unwrap();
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
