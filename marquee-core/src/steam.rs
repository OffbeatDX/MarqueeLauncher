use crate::config;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

const MAX_ART_BYTES: u64 = 10 * 1024 * 1024;

/// Ask Steam to start `appid`. Windows hands back the `cmd /c start` child,
/// which exits as soon as Steam has the URL. Elsewhere the opener is reaped
/// here, on a thread of its own: `xdg-open` may wait on the handler it ran,
/// which says nothing about the game, so the session follows only the track
/// image (`None`).
#[cfg(windows)]
pub fn launch(appid: u32) -> Result<Option<Child>, String> {
    let uri = format!("steam://rungameid/{appid}");
    // Only a hand-off to Steam (which starts the game), so no console for it.
    let mut cmd = Command::new(crate::launch::system32_exe("cmd.exe"));
    cmd.args(["/d", "/c", "start", "", &uri]);
    crate::launch::no_console(&mut cmd);
    cmd.spawn()
        .map(Some)
        .map_err(|e| format!("Couldn't hand off to Steam: {e}"))
}

#[cfg(not(windows))]
pub fn launch(appid: u32) -> Result<Option<Child>, String> {
    use std::process::Stdio;
    let uri = format!("steam://rungameid/{appid}");
    let spawn = |program: &str| {
        Command::new(program)
            .arg(&uri)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    };
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let child = match spawn(opener) {
        Ok(c) => c,
        // No opener installed: Steam's own binary takes the URL too.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            spawn("steam").map_err(|e| format!("Couldn't hand off to Steam: {e}"))?
        }
        Err(e) => return Err(format!("Couldn't hand off to Steam: {e}")),
    };
    let spawned = std::thread::Builder::new()
        .name("steam-opener".into())
        .spawn(move || {
            let mut child = child;
            match child.wait() {
                Ok(st) if !st.success() => log::warn!("steam: the URL opener exited with {st}"),
                Ok(_) => {}
                Err(e) => log::warn!("steam: waiting on the URL opener failed: {e}"),
            }
        });
    if let Err(e) = spawned {
        log::warn!("steam: couldn't start the opener reaper: {e}");
    }
    Ok(None)
}

/// Banners narrower than this get re-fetched. A 16:9 crop of the 1920x620
/// `library_hero.jpg` is ~1100px wide; the fallbacks — `capsule_616x353.jpg` and
/// the 460px `header.jpg` older installs cached under the same filename — sit
/// below it, so a later fetch retries the hero.
const BANNER_GOOD_WIDTH: u32 = 1000;

/// Bump when the banner pipeline changes (v2: logo compositing, v3: per-game logo
/// placement from appinfo.vdf, v4: 16:9 crop with crop-safe logo placement) so
/// already-cached hero banners regenerate once. Tracked in a `{appid}_banner.ver`
/// sidecar because the upgrade can't be detected from the image itself.
const BANNER_VERSION: u32 = 4;

pub fn fetch_art(appid: u32) -> Result<(String, Option<String>), String> {
    let dir = config::steam_art_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let cover = dir.join(format!("{appid}_cover.jpg"));
    let banner = dir.join(format!("{appid}_banner.jpg"));
    let ver = dir.join(format!("{appid}_banner.ver"));

    let done = |cover: &Path, banner: &Path| {
        (
            if cover.exists() {
                cover.to_string_lossy().into_owned()
            } else {
                Default::default()
            },
            banner
                .exists()
                .then(|| banner.to_string_lossy().into_owned()),
        )
    };
    if cover.exists() && banner_fresh(&banner, &ver) {
        return Ok(done(&cover, &banner));
    }

    let urls = art_urls(appid);

    // Hero art is fetched at most once and reused: it can supply both a portrait
    // Covers missed and the banner. Cache both raw bytes and (if needed) the decoded image
    // so a double fallback (cover + banner) decodes the hero JPEG once instead of twice.
    let mut hero_bytes: Option<Vec<u8>> = None;
    let mut hero_decoded: Option<image::DynamicImage> = None;
    let fetch_hero = |u: &Vec<String>| u.iter().find_map(|url| fetch_bytes(url).ok());

    if !cover.exists() {
        // Last resort after every capsule URL misses: a portrait crop of the hero,
        // so the tile shows real art instead of a letter placeholder. A missing
        // cover is not fatal; the banner may still load.
        if !urls.cover.iter().any(|u| download(u, &cover).is_ok()) {
            hero_bytes = fetch_hero(&urls.hero);
            hero_decoded = hero_bytes
                .as_deref()
                .and_then(|b| image::load_from_memory(b).ok());
            match hero_decoded.as_ref().and_then(portrait_from_hero_img) {
                Some(bytes) => {
                    if let Err(e) = write_atomic(&cover, &bytes) {
                        log::warn!("Steam cover write failed (appid {appid}): {e}");
                    }
                }
                None => {
                    log::warn!("Steam cover fetch failed (appid {appid}): no portrait or hero art")
                }
            }
        }
    }

    // Overwriting the same banner filename upgrades entries whose config already
    // points at it; the decoded-art cache keys on mtime, so it refreshes on its own.
    if !banner_fresh(&banner, &ver) {
        match hero_bytes.take().or_else(|| fetch_hero(&urls.hero)) {
            Some(hero) => {
                // Hero art is usually titleless key art; Steam's library renders the
                // game's logo over it, so do the same when a logo exists.
                let logo = urls.logo.iter().find_map(|u| fetch_bytes(u).ok());
                let composed = if let Some(img) = hero_decoded {
                    compose_banner_img(&img, logo.as_deref(), urls.logo_pos.as_ref())
                } else {
                    compose_banner(&hero, logo.as_deref(), urls.logo_pos.as_ref())
                };
                let bytes = composed.unwrap_or(hero);
                match write_atomic(&banner, &bytes) {
                    Ok(()) => {
                        if let Err(e) = write_atomic(&ver, BANNER_VERSION.to_string().as_bytes()) {
                            log::warn!("Steam banner version write failed (appid {appid}): {e}");
                        }
                    }
                    Err(e) => log::warn!("Steam banner write failed (appid {appid}): {e}"),
                }
            }
            None => {
                // No hero (older/delisted titles). These fallbacks have the title
                // baked in, so no compositing; no .ver file is written, which keeps
                // the hero retry alive for a later fetch.
                if !urls
                    .banner_fallback
                    .iter()
                    .any(|u| download(u, &banner).is_ok())
                    && !banner.exists()
                {
                    log::warn!("Steam banner fetch failed (appid {appid})");
                }
            }
        }
    }

    Ok(done(&cover, &banner))
}

/// Ordered candidate URLs for each art slot. Newer / alt-art titles publish art
/// only under hashed `store_item_assets` paths, older ones only under the classic
/// fixed paths — so each list layers: store API (authoritative, public), then the
/// local appinfo.vdf hashes (the only public source for logo hashes), then the
/// classic fixed URLs.
struct ArtUrls {
    /// Portrait cover, 600x900.
    cover: Vec<String>,
    /// Wide titleless key art for the banner.
    hero: Vec<String>,
    /// Logo overlay for banner compositing.
    logo: Vec<String>,
    /// Title-baked wide art used when no hero exists.
    banner_fallback: Vec<String>,
    logo_pos: Option<crate::appinfo::LogoPosition>,
}

fn is_safe_asset_subpath(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('/')
        && !s.contains("..")
        && !s.contains('@')
        && !s.contains('\\')
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/'))
}

fn is_safe_asset_rel(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.contains("..")
        && !rel.contains('@')
        && !rel.contains('\\')
        && !rel.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn art_urls(appid: u32) -> ArtUrls {
    let classic = format!("https://cdn.cloudflare.steamstatic.com/steam/apps/{appid}");
    let hashed = format!("https://shared.steamstatic.com/store_item_assets/steam/apps/{appid}");
    let mut u = ArtUrls {
        cover: Vec::new(),
        hero: Vec::new(),
        logo: Vec::new(),
        banner_fallback: Vec::new(),
        logo_pos: None,
    };
    fn push(list: &mut Vec<String>, url: Option<String>) {
        if let Some(url) = url {
            if !list.contains(&url) {
                list.push(url);
            }
        }
    }

    if let Some((fmt, assets)) = store_api_assets(appid) {
        let api = |key: &str| -> Option<String> {
            let file = assets.get(key)?.as_str()?;
            if !is_safe_asset_subpath(file) {
                return None;
            }
            let rel = fmt.replacen("${FILENAME}", file, 1);
            if !is_safe_asset_rel(&rel) {
                return None;
            }
            Some(format!(
                "https://shared.steamstatic.com/store_item_assets/{rel}"
            ))
        };
        push(&mut u.cover, api("library_capsule"));
        push(&mut u.cover, api("library_capsule_2x"));
        push(&mut u.hero, api("library_hero"));
        push(&mut u.hero, api("library_hero_2x"));
        push(&mut u.banner_fallback, api("main_capsule"));
        push(&mut u.banner_fallback, api("header"));
    }

    // The store API exposes no logo asset; the local appinfo.vdf does, along with
    // the same hashed paths for everything else (useful when the API is down).
    if let Some(a) = crate::appinfo::library_assets(appid) {
        u.logo_pos = a.logo_position;
        for p in a.capsule.into_iter().filter(|s| is_safe_asset_subpath(s)) {
            push(&mut u.cover, Some(format!("{hashed}/{p}")));
        }
        for p in a.hero.into_iter().filter(|s| is_safe_asset_subpath(s)) {
            push(&mut u.hero, Some(format!("{hashed}/{p}")));
        }
        for p in a.logo.into_iter().filter(|s| is_safe_asset_subpath(s)) {
            push(&mut u.logo, Some(format!("{hashed}/{p}")));
        }
        for p in a.header.into_iter().filter(|s| is_safe_asset_subpath(s)) {
            push(&mut u.banner_fallback, Some(format!("{hashed}/{p}")));
        }
    }

    push(&mut u.cover, Some(format!("{classic}/library_600x900.jpg")));
    push(&mut u.hero, Some(format!("{classic}/library_hero.jpg")));
    push(&mut u.logo, Some(format!("{classic}/logo_2x.png")));
    push(&mut u.logo, Some(format!("{classic}/logo.png")));
    push(
        &mut u.banner_fallback,
        Some(format!("{classic}/capsule_616x353.jpg")),
    );
    push(
        &mut u.banner_fallback,
        Some(format!("{classic}/header.jpg")),
    );
    u
}

fn banner_fresh(banner: &Path, ver: &Path) -> bool {
    image_width(banner).is_some_and(|w| w >= BANNER_GOOD_WIDTH)
        && std::fs::read_to_string(ver)
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            == Some(BANNER_VERSION)
}

fn image_width(path: &Path) -> Option<u32> {
    image::image_dimensions(path).ok().map(|(w, _)| w)
}

/// Bake the banner at the UI's 16:9 aspect. Steam heroes are ~3.1:1 and every
/// consumer cover-fits — the main hero pane into an exact 16:9 frame — so a raw
/// hero loses its left and right thirds on screen, taking corner-pinned logos
/// (Tekken 8, Forza Horizon) with it. Center-cropping here means the hero pane
/// shows the whole banner, crop-free.
///
/// The logo is always centered horizontally — the only placement that survives
/// cover-fit at any aspect — while the pinned position picks the vertical band,
/// keeping some of the artist's intent. Steam's box percentages cap the logo size
/// (they were authored against the untrimmed logo canvas, so clamp hard).
fn compose_banner(
    hero_bytes: &[u8],
    logo_bytes: Option<&[u8]>,
    pos: Option<&crate::appinfo::LogoPosition>,
) -> Option<Vec<u8>> {
    let hero = image::load_from_memory(hero_bytes).ok()?;
    compose_banner_img(&hero, logo_bytes, pos)
}

fn compose_banner_img(
    hero_img: &image::DynamicImage,
    logo_bytes: Option<&[u8]>,
    pos: Option<&crate::appinfo::LogoPosition>,
) -> Option<Vec<u8>> {
    use crate::appinfo::Pin;

    const MAX_DIM: u32 = 16_384;
    let hero = hero_img.to_rgba8();
    let (hw, hh) = hero.dimensions();
    if hw == 0 || hh == 0 || hw > MAX_DIM || hh > MAX_DIM {
        return None;
    }
    let crop_w = ((u64::from(hh) * 16 / 9).min(u64::from(hw))) as u32;
    let x0 = (hw - crop_w) / 2;
    let mut out = image::imageops::crop_imm(&hero, x0, 0, crop_w, hh).to_image();
    let (hw, hh) = out.dimensions();

    let logo = logo_bytes
        .and_then(|b| image::load_from_memory(b).ok())
        .map(image::DynamicImage::into_rgba8)
        .and_then(|l| trim_transparent(&l));
    if let Some(logo) = logo {
        let (box_w, box_h) = match pos {
            Some(p) => (
                (p.width_pct / 100.0).clamp(0.05, 0.52),
                (p.height_pct / 100.0).clamp(0.05, 0.34),
            ),
            None => (0.5, 0.34),
        };
        let (lw, lh) = logo.dimensions();
        if lw <= MAX_DIM && lh <= MAX_DIM {
            let scale = ((hw as f32 * box_w) / lw as f32).min((hh as f32 * box_h) / lh as f32);
            let tw = ((lw as f32 * scale).round() as u32).clamp(1, hw);
            let th = ((lh as f32 * scale).round() as u32).clamp(1, hh);
            let logo =
                image::imageops::resize(&logo, tw, th, image::imageops::FilterType::CatmullRom);

            let margin = (u64::from(hh) * 7 / 100) as u32;
            let x = (hw - tw) / 2;
            let y = match pos.map_or(Pin::CenterCenter, |p| p.pinned) {
                Pin::UpperCenter => margin,
                Pin::CenterCenter => (hh - th) / 2,
                Pin::BottomLeft | Pin::BottomCenter => (hh - th).saturating_sub(margin),
            };
            image::imageops::overlay(&mut out, &logo, i64::from(x), i64::from(y));
        }
    }

    let mut buf = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
    image::DynamicImage::ImageRgba8(out)
        .to_rgb8()
        .write_with_encoder(enc)
        .ok()?;
    Some(buf)
}

/// Build a 600x900 portrait cover from landscape hero art by center-cropping the
/// widest 2:3 column and scaling. Last-resort cover for games that ship no capsule.
fn portrait_from_hero_img(hero_img: &image::DynamicImage) -> Option<Vec<u8>> {
    const TW: u32 = 600;
    const TH: u32 = 900;
    const MAX_DIM: u32 = 16_384;
    let hero = hero_img.to_rgb8();
    let (hw, hh) = hero.dimensions();
    if hw == 0 || hh == 0 || hw > MAX_DIM || hh > MAX_DIM {
        return None;
    }
    let crop_w = ((u64::from(hh) * u64::from(TW) / u64::from(TH)).min(u64::from(hw))) as u32;
    let x0 = (hw - crop_w) / 2;
    let cropped = image::imageops::crop_imm(&hero, x0, 0, crop_w, hh).to_image();
    let scaled = image::imageops::resize(&cropped, TW, TH, image::imageops::FilterType::CatmullRom);
    let mut buf = Vec::new();
    let enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, 90);
    image::DynamicImage::ImageRgb8(scaled)
        .write_with_encoder(enc)
        .ok()?;
    Some(buf)
}

/// Logos ship on a transparent canvas with arbitrary padding; crop to the visible
/// pixels so scaling and centering come out consistent across games. `None` when
/// the image has no visible pixels at all.
fn trim_transparent(img: &image::RgbaImage) -> Option<image::RgbaImage> {
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for (x, y, p) in img.enumerate_pixels() {
        if p[3] > 8 {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
    }
    if x0 > x1 {
        return None;
    }
    Some(image::imageops::crop_imm(img, x0, y0, x1 - x0 + 1, y1 - y0 + 1).to_image())
}

pub struct InstalledGame {
    pub appid: u32,
    pub name: String,
    pub exe: String,
}

/// Steamworks Common Redistributables, Proton Experimental / Hotfix / EasyAntiCheat
/// and the Steam Linux Runtimes: tools Steam installs as apps, not games.
const SKIP_APPIDS: &[u32] = &[228980, 1070560, 1391110, 1628350, 1493710, 2180100];

/// Tool names Steam reuses across versions (every "Proton 9.0", every new
/// runtime), so a name rule catches the ones no appid list can.
const SKIP_NAME_PREFIXES: &[&str] = &[
    "Proton ",
    "Steam Linux Runtime",
    "Steamworks Common Redistributables",
];

fn is_steam_tool(appid: u32, name: &str) -> bool {
    SKIP_APPIDS.contains(&appid) || SKIP_NAME_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// What makes two library paths the same library. Windows paths ignore case
/// and slash direction; on Unix the same library is often reached through a
/// link (`~/.steam/steam` → `~/.local/share/Steam`), and case matters.
#[cfg(windows)]
fn library_key(p: &Path) -> PathBuf {
    let k = p.to_string_lossy().to_lowercase().replace('/', "\\");
    PathBuf::from(k.trim_end_matches('\\'))
}

#[cfg(not(windows))]
fn library_key(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

pub fn installed_games(extra_libraries: &[String]) -> Vec<InstalledGame> {
    let mut libs: Vec<PathBuf> = Vec::new();
    if let Some(root) = steam_root() {
        if let Ok(text) = std::fs::read_to_string(root.join("steamapps").join("libraryfolders.vdf"))
        {
            libs.extend(vdf_values(&text, "path").into_iter().map(PathBuf::from));
        }
        libs.push(root);
    }
    libs.extend(extra_libraries.iter().map(PathBuf::from));
    let mut seen: Vec<PathBuf> = Vec::new();
    libs.retain(|l| {
        let k = library_key(l);
        if seen.contains(&k) {
            false
        } else {
            seen.push(k);
            true
        }
    });

    let mut games: Vec<InstalledGame> = Vec::new();
    for lib in libs {
        let steamapps = lib.join("steamapps");
        let Ok(rd) = std::fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let fname = name.to_string_lossy();
            if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let (appid, title, installdir) = parse_acf_fields(&text);
            let Some(appid) = appid else {
                continue;
            };
            if games.iter().any(|g| g.appid == appid)
                || title.is_empty()
                || is_steam_tool(appid, &title)
            {
                continue;
            }
            let exe = installdir
                .filter(|d| is_safe_installdir(d))
                .map(|d| guess_exe(&steamapps.join("common").join(d)))
                .unwrap_or_default();
            games.push(InstalledGame {
                appid,
                name: title,
                exe,
            });
        }
    }
    games.sort_by_key(|a| a.name.to_lowercase());
    games
}

fn parse_acf_fields(text: &str) -> (Option<u32>, String, Option<String>) {
    let mut appid = None;
    let mut name = String::new();
    let mut installdir = None;
    for line in text.lines() {
        let mut parts = line.split('"');
        let _ = parts.next();
        let Some(k) = parts.next() else { continue };
        let _ = parts.next();
        let Some(v) = parts.next() else { continue };
        if appid.is_none() && k.eq_ignore_ascii_case("appid") {
            appid = v.parse().ok();
        } else if name.is_empty() && k.eq_ignore_ascii_case("name") {
            name = v.replace("\\\\", "\\");
        } else if installdir.is_none() && k.eq_ignore_ascii_case("installdir") {
            installdir = Some(v.replace("\\\\", "\\"));
        }
        if appid.is_some() && !name.is_empty() && installdir.is_some() {
            break;
        }
    }
    (appid, name, installdir)
}

fn is_safe_installdir(dir: &str) -> bool {
    !dir.is_empty()
        && Path::new(dir)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

#[cfg(windows)]
pub fn steam_root() -> Option<PathBuf> {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_SZ};
    static STEAM_ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    STEAM_ROOT
        .get_or_init(|| {
            let subkey: Vec<u16> = "Software\\Valve\\Steam\0".encode_utf16().collect();
            let value_name: Vec<u16> = "SteamPath\0".encode_utf16().collect();
            let mut buf = [0u16; 1024];
            let mut bytes = (buf.len() * 2) as u32;
            // SAFETY: `subkey` and `value_name` are NUL-terminated; `buf` holds `bytes` writable bytes.
            let rc = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    subkey.as_ptr(),
                    value_name.as_ptr(),
                    RRF_RT_REG_SZ,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut bytes,
                )
            };
            if rc == ERROR_SUCCESS {
                let len = (bytes as usize / 2).min(buf.len()).saturating_sub(1);
                let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]).trim());
                if p.is_dir() {
                    return Some(p);
                }
            }
            std::env::var_os("ProgramFiles(x86)")
                .map(|p| PathBuf::from(p).join("Steam"))
                .filter(|p| p.is_dir())
        })
        .clone()
}

/// The first of Steam's usual homes that holds a Steam install: native and
/// distro packages, Debian's, the Flatpak and the Snap.
#[cfg(target_os = "linux")]
pub fn steam_root() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
    [
        ".local/share/Steam",
        ".steam/steam",
        ".steam/root",
        ".steam/debian-installation",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam",
        "snap/steam/common/.local/share/Steam",
    ]
    .iter()
    .map(|rel| home.join(rel))
    .find(|p| is_steam_root(p))
}

#[cfg(target_os = "macos")]
pub fn steam_root() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").filter(|h| !h.is_empty())?);
    Some(home.join("Library/Application Support/Steam")).filter(|p| is_steam_root(p))
}

#[cfg(all(not(windows), not(target_os = "linux"), not(target_os = "macos")))]
pub fn steam_root() -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
fn is_steam_root(p: &Path) -> bool {
    p.is_dir()
        && (p.join("steamapps").is_dir() || p.join("config").join("libraryfolders.vdf").is_file())
}

fn vdf_values(text: &str, key: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let tokens: Vec<&str> = line.split('"').collect();
        if tokens.len() >= 4 && tokens[1].eq_ignore_ascii_case(key) {
            out.push(tokens[3].replace("\\\\", "\\"));
        }
    }
    out
}

#[cfg(windows)]
fn guess_exe(dir: &Path) -> String {
    let mut best: Option<(u64, String)> = None;
    let Ok(rd) = std::fs::read_dir(dir) else {
        return String::new();
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let is_exe = p
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
        if !is_exe {
            continue;
        }
        let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            continue;
        };
        let lower = name.to_lowercase();
        if lower.starts_with("unins")
            || lower.contains("crashhandler")
            || lower.contains("crashreport")
            || lower.contains("redist")
            || lower.contains("dxsetup")
        {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        if best.as_ref().is_none_or(|(s, _)| size > *s) {
            best = Some((size, name));
        }
    }
    best.map(|(_, n)| n).unwrap_or_default()
}

/// The game's launchable file in its install folder (else in `bin/`): a
/// native binary ahead of a launcher script. Only the file name, as the
/// track image wants it.
#[cfg(not(windows))]
fn guess_exe(dir: &Path) -> String {
    use std::io::Read as _;
    use std::os::unix::fs::PermissionsExt;
    let scan = |dir: &Path| -> Option<String> {
        let rd = std::fs::read_dir(dir).ok()?;
        let cands: Vec<Candidate> = rd
            .flatten()
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                let name = entry.file_name().to_str()?.to_owned();
                let mut head = [0u8; 4];
                let n = std::fs::File::open(entry.path())
                    .and_then(|mut f| f.read(&mut head))
                    .unwrap_or(0);
                let head = &head[..n];
                Some(Candidate {
                    executable: meta.permissions().mode() & 0o111 != 0,
                    elf: head == b"\x7fELF",
                    shebang: head.starts_with(b"#!"),
                    size: meta.len(),
                    name,
                })
            })
            .collect();
        pick_launchable(&cands).map(str::to_owned)
    };
    scan(dir)
        .or_else(|| scan(&dir.join("bin")))
        .unwrap_or_default()
}

/// One file in a game folder, as [`pick_launchable`] judges it.
#[cfg(any(not(windows), test))]
struct Candidate {
    name: String,
    size: u64,
    executable: bool,
    /// Starts with the ELF magic.
    elf: bool,
    /// Starts with `#!`.
    shebang: bool,
}

/// The best launchable candidate: executable, and an ELF binary (preferring
/// a `.x86_64` one, then the largest) or else a shell script (`.sh` or a
/// shebang). Uninstallers, crash reporters, redistributables, setup tools,
/// Steam's helper binaries and shared libraries are never it.
#[cfg(any(not(windows), test))]
fn pick_launchable(cands: &[Candidate]) -> Option<&str> {
    let skipped = |name: &str| {
        let lower = name.to_ascii_lowercase();
        ["crash", "unins", "redist", "vcredist", "setup", "steam_"]
            .iter()
            .any(|w| lower.contains(w))
            || lower.starts_with("lib")
            || lower.ends_with(".so")
            || lower.contains(".so.")
    };
    cands
        .iter()
        .filter(|c| c.executable && !skipped(&c.name))
        .filter_map(|c| {
            let script = c.shebang || c.name.to_ascii_lowercase().ends_with(".sh");
            let tier = if c.elf {
                2
            } else if script {
                1
            } else {
                return None;
            };
            let x86_64 = c.name.to_ascii_lowercase().ends_with(".x86_64");
            Some(((tier, x86_64, c.size), c))
        })
        // Ties go to the alphabetically first name, so the pick is stable.
        .max_by(|(a, ca), (b, cb)| a.cmp(b).then_with(|| cb.name.cmp(&ca.name)))
        .map(|(_, c)| c.name.as_str())
}

fn download(url: &str, dest: &Path) -> Result<(), String> {
    write_atomic(dest, &fetch_bytes(url)?)
}

/// Asset filenames from the public store API (IStoreBrowseService/GetItems).
/// Returns `asset_url_format` (e.g. `steam/apps/<id>/${FILENAME}?t=<ts>`) plus the
/// assets object whose values are `<hash>/<file>` names that fill the `${FILENAME}`
/// slot. Covers capsule/hero/header — the library logo is not exposed here.
fn store_api_assets(appid: u32) -> Option<(String, serde_json::Value)> {
    let agent = crate::http::agent(10, 30, 30);
    let input = format!(
        r#"{{"ids":[{{"appid":{appid}}}],"context":{{"country_code":"US"}},"data_request":{{"include_assets":true}}}}"#
    );
    let body = agent
        .get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/")
        .query("input_json", &input)
        .call()
        .ok()?
        .body_mut()
        .read_to_string()
        .ok()?;
    let v: serde_json::Value = serde_json::from_str(&body).ok()?;
    let assets = v
        .get("response")?
        .get("store_items")?
        .get(0)?
        .get("assets")?;
    let fmt = assets.get("asset_url_format")?.as_str()?.to_owned();
    Some((fmt, assets.clone()))
}

fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
    let agent = crate::http::agent(10, 30, 30);
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    // One byte past the cap tells "exactly at the cap" from "cut off"; a cut
    // image would be cached as a corrupt file.
    resp.into_body()
        .into_reader()
        .take(MAX_ART_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.is_empty() {
        return Err("empty response".into());
    }
    if buf.len() as u64 > MAX_ART_BYTES {
        return Err(format!("larger than {MAX_ART_BYTES} bytes"));
    }
    Ok(buf)
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    marquee_asio_shared::atomic_write(dest, bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand(name: &str, size: u64, executable: bool, elf: bool, shebang: bool) -> Candidate {
        Candidate {
            name: name.into(),
            size,
            executable,
            elf,
            shebang,
        }
    }

    #[test]
    fn launchable_prefers_native_binaries() {
        let c = [
            cand("start.sh", 900, true, false, true),
            cand("Game.x86", 5_000, true, true, false),
            cand("Game.x86_64", 4_000, true, true, false),
            cand("README.txt", 9_000, false, false, false),
        ];
        assert_eq!(pick_launchable(&c), Some("Game.x86_64"));
        // Without the .x86_64 suffix, the largest binary wins.
        let c = [
            cand("small", 10, true, true, false),
            cand("big", 1_000, true, true, false),
        ];
        assert_eq!(pick_launchable(&c), Some("big"));
    }

    #[test]
    fn launchable_falls_back_to_scripts() {
        let c = [
            cand("run.sh", 100, true, false, false),
            cand("data.pak", 99_000, true, false, false),
            cand("launch", 50, true, false, true),
        ];
        // Both are scripts (by name or shebang); the larger wins.
        assert_eq!(pick_launchable(&c), Some("run.sh"));
        // A script that isn't executable is no pick.
        assert_eq!(
            pick_launchable(&[cand("run.sh", 100, false, false, true)]),
            None
        );
    }

    #[test]
    fn launchable_skips_helpers_and_libraries() {
        let c = [
            cand("UnityCrashHandler64", 9_000, true, true, false),
            cand("libsteam_api.so", 9_000, true, true, false),
            cand("libfoo.so.1", 9_000, true, true, false),
            cand("steam_appid_helper", 9_000, true, true, false),
            cand("setup", 9_000, true, true, false),
            cand("vcredist_x64", 9_000, true, true, false),
            cand("game.bin", 100, true, true, false),
        ];
        assert_eq!(pick_launchable(&c), Some("game.bin"));
        assert_eq!(pick_launchable(&[]), None);
    }

    #[test]
    fn steam_tools_are_not_games() {
        assert!(is_steam_tool(228980, "Steamworks Common Redistributables"));
        assert!(is_steam_tool(1493710, "Proton Experimental"));
        assert!(is_steam_tool(9, "Proton 9.0"));
        assert!(is_steam_tool(9, "Steam Linux Runtime 3.0 (sniper)"));
        assert!(!is_steam_tool(620, "Portal 2"));
        assert!(!is_steam_tool(9, "Protonwars"));
    }

    #[test]
    fn library_key_folds_the_same_library() {
        let dir = std::env::temp_dir().join(format!("mq_steamlib_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(windows)]
        assert_eq!(
            library_key(Path::new("D:/SteamLibrary/")),
            library_key(Path::new(r"d:\steamlibrary"))
        );
        #[cfg(unix)]
        {
            assert_eq!(library_key(&dir), library_key(&dir.join(".")));
            let link = dir.with_extension("link");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&dir, &link).unwrap();
            assert_eq!(library_key(&link), library_key(&dir));
            let _ = std::fs::remove_file(&link);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vdf_values_reads_quoted_pairs() {
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\t\"2420510\"\n\t\"name\"\t\t\"HoloCure - Save the Fans!\"\n\t\"installdir\"\t\t\"HoloCure\"\n}\n";
        assert_eq!(vdf_values(acf, "appid"), vec!["2420510"]);
        assert_eq!(vdf_values(acf, "name"), vec!["HoloCure - Save the Fans!"]);
        assert_eq!(vdf_values(acf, "installdir"), vec!["HoloCure"]);
        assert!(vdf_values(acf, "missing").is_empty());
    }

    fn png_bytes(img: image::RgbaImage) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    #[test]
    fn trim_transparent_crops_to_visible_pixels() {
        let mut img = image::RgbaImage::new(48, 28);
        for y in 4..24 {
            for x in 4..44 {
                img.put_pixel(x, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        let trimmed = trim_transparent(&img).unwrap();
        assert_eq!(trimmed.dimensions(), (40, 20));
        assert!(trim_transparent(&image::RgbaImage::new(8, 8)).is_none());
    }

    #[test]
    fn compose_banner_crops_hero_to_16_9_and_centers_logo() {
        let hero = image::RgbaImage::from_pixel(200, 64, image::Rgba([200, 0, 0, 255]));
        let mut logo = image::RgbaImage::new(48, 28);
        for y in 4..24 {
            for x in 4..44 {
                logo.put_pixel(x, y, image::Rgba([0, 0, 255, 255]));
            }
        }
        let out = compose_banner(&png_bytes(hero), Some(&png_bytes(logo)), None).unwrap();
        let img = image::load_from_memory(&out).unwrap().into_rgb8();
        // 200x64 hero center-cropped to 16:9 -> 113x64.
        assert_eq!(img.dimensions(), (113, 64));
        let center = img.get_pixel(56, 32);
        assert!(
            center[2] > 150 && center[0] < 100,
            "center should be logo blue: {center:?}"
        );
        let corner = img.get_pixel(2, 2);
        assert!(
            corner[0] > 150 && corner[2] < 100,
            "corner should be hero red: {corner:?}"
        );
    }

    #[test]
    fn compose_banner_keeps_bottom_pin_in_lower_band_centered() {
        let hero = image::RgbaImage::from_pixel(200, 64, image::Rgba([200, 0, 0, 255]));
        let logo = image::RgbaImage::from_pixel(50, 32, image::Rgba([0, 0, 255, 255]));
        let pos = crate::appinfo::LogoPosition {
            pinned: crate::appinfo::Pin::BottomLeft,
            width_pct: 25.0,
            height_pct: 50.0,
        };
        let out = compose_banner(&png_bytes(hero), Some(&png_bytes(logo)), Some(&pos)).unwrap();
        let img = image::load_from_memory(&out).unwrap().into_rgb8();
        assert_eq!(img.dimensions(), (113, 64));
        // Box 25% x 34% of 113x64 -> logo 28x18, centered at x, bottom margin 4px:
        // occupies x 42..70, y 42..60. The left edge must stay hero — a flush
        // bottom-left logo is exactly what cover-fit cropping used to cut off.
        let bc = img.get_pixel(56, 50);
        assert!(
            bc[2] > 150 && bc[0] < 100,
            "bottom-center should be logo blue: {bc:?}"
        );
        let left = img.get_pixel(5, 60);
        assert!(
            left[0] > 150 && left[2] < 100,
            "bottom-left should be hero red: {left:?}"
        );
        let tr = img.get_pixel(108, 3);
        assert!(
            tr[0] > 150 && tr[2] < 100,
            "top-right should be hero red: {tr:?}"
        );
    }

    #[test]
    fn compose_banner_without_usable_logo_still_crops_hero() {
        let hero = image::RgbaImage::from_pixel(64, 32, image::Rgba([200, 0, 0, 255]));
        let transparent = image::RgbaImage::new(16, 16);
        for logo in [None, Some(png_bytes(transparent))] {
            let out = compose_banner(&png_bytes(hero.clone()), logo.as_deref(), None).unwrap();
            let img = image::load_from_memory(&out).unwrap().into_rgb8();
            assert_eq!(img.dimensions(), (56, 32));
            let p = img.get_pixel(28, 16);
            assert!(p[0] > 150 && p[2] < 100, "should be plain hero red: {p:?}");
        }
    }

    #[test]
    #[ignore = "hits the live Steam CDN; run with -- --ignored (SMOKE_APPID overrides the default)"]
    fn compose_banner_live_smoke() {
        let appid: u32 = std::env::var("SMOKE_APPID")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(620);
        let urls = art_urls(appid);
        let hero = urls.hero.iter().find_map(|u| fetch_bytes(u).ok()).unwrap();
        let logo = urls.logo.iter().find_map(|u| fetch_bytes(u).ok());
        eprintln!("logo_position({appid}) = {:?}", urls.logo_pos);
        let out = compose_banner(&hero, logo.as_deref(), urls.logo_pos.as_ref()).unwrap();
        let (w, h) = image::load_from_memory(&out)
            .unwrap()
            .into_rgb8()
            .dimensions();
        assert!(w >= BANNER_GOOD_WIDTH, "cropped banner too narrow: {w}");
        assert!(
            (w as f32 / h as f32 - 16.0 / 9.0).abs() < 0.02,
            "not 16:9: {w}x{h}"
        );
        let dest = std::env::temp_dir().join(format!("marquee-compose-smoke-{appid}.jpg"));
        std::fs::write(&dest, &out).unwrap();
        eprintln!("wrote {}", dest.display());
    }

    #[test]
    fn image_width_reads_dimensions_and_handles_missing() {
        let dir = std::env::temp_dir().join("marquee-steam-test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("probe.png");
        image::DynamicImage::ImageRgba8(image::RgbaImage::new(5, 3))
            .save(&p)
            .unwrap();
        assert_eq!(image_width(&p), Some(5));
        assert_eq!(image_width(&dir.join("missing.png")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vdf_values_unescapes_library_paths() {
        let vdf = "\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"C:\\\\Program Files (x86)\\\\Steam\"\n\t}\n\t\"1\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\SteamLibrary\"\n\t}\n}\n";
        assert_eq!(
            vdf_values(vdf, "path"),
            vec!["C:\\Program Files (x86)\\Steam", "D:\\SteamLibrary"]
        );
    }

    #[test]
    fn validates_installdir_and_asset_paths() {
        assert!(is_safe_installdir("Portal 2"));
        assert!(!is_safe_installdir(""));
        assert!(!is_safe_installdir("../outside"));
        assert!(!is_safe_installdir("/abs/path"));

        assert!(is_safe_asset_subpath("hash/library_600x900.jpg"));
        assert!(!is_safe_asset_subpath("../secret"));
        assert!(!is_safe_asset_subpath("/leading"));
        assert!(!is_safe_asset_subpath("user@evil.com/x.png"));
        assert!(!is_safe_asset_subpath("a b.png"));

        assert!(is_safe_asset_rel("steam/apps/620/hero.jpg?t=123"));
        assert!(!is_safe_asset_rel("steam/apps/620/../secret"));
        assert!(!is_safe_asset_rel("steam/apps/620/hero\n.jpg"));
    }

    #[test]
    fn compose_banner_handles_tall_narrow_aspect_safely() {
        let tall = image::DynamicImage::ImageRgba8(image::RgbaImage::new(10, 1000));
        let mut bytes = Vec::new();
        tall.write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        let out = compose_banner(&bytes, None, None).unwrap();
        assert!(!out.is_empty());
    }
}
