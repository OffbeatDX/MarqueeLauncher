use crate::config;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Child;
#[cfg(windows)]
use std::process::Command;

const MAX_ART_BYTES: u64 = 10 * 1024 * 1024;

/// Ask Steam to start `appid`. Hands back the `cmd /c start` child, which exits
/// as soon as Steam has the URL.
#[cfg(windows)]
pub(crate) fn launch(appid: u32) -> Result<Child, String> {
    let uri = format!("steam://rungameid/{appid}");
    // Only a hand-off to Steam (which starts the game), so no console for it.
    let mut cmd = Command::new(crate::launch::system32_exe("cmd.exe"));
    cmd.args(["/d", "/c", "start", "", &uri]);
    crate::launch::no_console(&mut cmd);
    cmd.spawn()
        .map_err(|e| format!("Couldn't hand off to Steam: {e}"))
}

#[cfg(target_os = "linux")]
pub(crate) fn launch(appid: u32) -> Result<Child, String> {
    crate::platform::linux_command("xdg-open")
        .arg(format!("steam://rungameid/{appid}"))
        .spawn()
        .map_err(|e| format!("Could not open Steam: {e}"))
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
fn library_key(p: &Path) -> PathBuf {
    let k = p.to_string_lossy().to_lowercase().replace('/', "\\");
    PathBuf::from(k.trim_end_matches('\\'))
}

fn libraries(extra_libraries: &[String]) -> Vec<PathBuf> {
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

    libs
}

/// Resolve the installation again at launch. Imports can be years old and Steam
/// can move a game to another library without changing its app ID.
pub(crate) fn game_dir(appid: u32, extra_libraries: &[String]) -> Option<PathBuf> {
    libraries(extra_libraries).into_iter().find_map(|lib| {
        let apps = lib.join("steamapps");
        let text = std::fs::read_to_string(apps.join(format!("appmanifest_{appid}.acf"))).ok()?;
        let (id, _, dir) = parse_acf_fields(&text);
        let dir = dir.filter(|d| id == Some(appid) && is_safe_installdir(d))?;
        let common = apps.join("common").canonicalize().ok()?;
        let root = common.join(dir).canonicalize().ok()?;
        (root != common && root.starts_with(&common) && root.is_dir()).then_some(root)
    })
}

pub fn installed_games(extra_libraries: &[String]) -> Vec<InstalledGame> {
    let mut games: Vec<InstalledGame> = Vec::new();
    for lib in libraries(extra_libraries) {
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
                .map(|d| {
                    guess_exe(
                        &steamapps.join("common").join(d),
                        &crate::appinfo::launch_paths(appid),
                    )
                })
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

#[cfg(target_os = "linux")]
pub fn steam_root() -> Option<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME")?);
    let data = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".local/share"));
    [
        data.join("Steam"),
        home.join(".steam/steam"),
        home.join(".var/app/com.valvesoftware.Steam/data/Steam"),
    ]
    .into_iter()
    .find(|p| p.join("steamapps").is_dir())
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

/// A launcher or redistributable can outlive the actual game. Never use it
/// as evidence of gameplay, even if Steam lists it as a launch option.
fn game_image(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    (lower.ends_with(".exe")
        || (cfg!(target_os = "linux") && (!lower.contains('.') || lower.ends_with(".x86_64"))))
        && !lower.starts_with("unins")
        && ![
            "launcher",
            "bootstrapper",
            "crashhandler",
            "crashreport",
            "crashpad",
            "redist",
            "dxsetup",
            "setup.exe",
            "easyanticheat",
            "start_protected_game",
            "unitycrash",
            "steamservice",
            "steamwebhelper",
            "vc_redist",
        ]
        .iter()
        .any(|needle| lower.contains(needle))
        && lower != "steam.exe"
}

fn guess_exe(dir: &Path, launch_paths: &[PathBuf]) -> String {
    for rel in launch_paths {
        if let Some(name) = rel.file_name().and_then(|n| n.to_str()) {
            if game_image(name) && dir.join(rel).is_file() {
                return name.into();
            }
        }
    }

    binaries(dir)
        .into_iter()
        .next()
        .and_then(|path| path.file_name()?.to_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Size is a last resort when neither Steam nor the configured image
/// identifies a game. These paths support tracking only, never ownership.
pub(crate) fn tracking_paths(
    appid: u32,
    libraries: &[String],
    image: Option<&str>,
) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let root = game_dir(appid, libraries)
        .ok_or("Steam game folder not found. Check the installation and Steam libraries.")?;
    let paths = select_game_paths(&root, &crate::appinfo::launch_paths(appid), image);
    if paths.is_empty() {
        return Err(
            "No Steam game executable found. Check the installation and game process.".into(),
        );
    }
    Ok((root, paths))
}

fn installed_binary(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let path = candidate.canonicalize().ok()?;
    (path.starts_with(root) && path.is_file() && game_image(path.file_name()?.to_str()?))
        .then_some(path)
}

fn shipping_stub(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let base = name
        .strip_suffix("-win64-shipping.exe")
        .or_else(|| name.strip_suffix("-win32-shipping.exe"))?;
    Some(format!("{base}.exe"))
}

fn select_game_paths(root: &Path, known: &[PathBuf], image: Option<&str>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for rel in known {
        if let Some(path) = installed_binary(root, &root.join(rel)) {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }

    let binaries = binaries(root);
    let named = |p: &Path, name: &str| {
        p.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))
    };
    // Imported images are often just the basename of a Steam launch path.
    // In that case don't widen the search to other copies with the same name.
    if let Some(image) = image.filter(|name| !paths.iter().any(|p| named(p, name))) {
        paths.extend(
            binaries
                .iter()
                .filter(|p| named(p, image))
                .filter_map(|p| installed_binary(root, p)),
        );
    }
    if paths.is_empty() {
        return binaries
            .iter()
            .find_map(|p| installed_binary(root, p))
            .into_iter()
            .collect();
    }

    // Unreal's root stub can outlive the playable process. Only substitute
    // a Shipping executable paired with a selected stub, regardless of size.
    let mut shipping = Vec::new();
    for binary in &binaries {
        let Some(stub) = shipping_stub(binary) else {
            continue;
        };
        if paths.iter().any(|p| named(p, &stub)) {
            if let Some(path) = installed_binary(root, binary) {
                shipping.push((stub, path));
            }
        }
    }
    paths.retain(|p| !shipping.iter().any(|(stub, _)| named(p, stub)));
    for (_, path) in shipping {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

fn binaries(dir: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    use std::os::windows::fs::MetadataExt;
    #[cfg(windows)]
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    // Search breadth-first, preferring actual packaged
    // binaries over root stubs. Bound work even for a broken manifest.
    let mut dirs = std::collections::VecDeque::from([(dir.to_owned(), 0)]);
    let mut found = Vec::new();
    let mut remaining = 20_000usize;
    while let Some((path, depth)) = dirs.pop_front() {
        let Ok(entries) = std::fs::read_dir(path) else {
            continue;
        };
        for entry in entries.take(remaining).flatten() {
            remaining -= 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            if !game_image(&name) && !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            #[cfg(windows)]
            if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                continue;
            }
            if meta.is_dir() {
                if depth < 6
                    && ![
                        "engine",
                        "_commonredist",
                        "redist",
                        "support",
                        "content",
                        "data",
                    ]
                    .contains(&name.to_ascii_lowercase().as_str())
                {
                    dirs.push_back((entry.path(), depth + 1));
                }
            } else if meta.is_file() {
                #[cfg(target_os = "linux")]
                if !name.to_ascii_lowercase().ends_with(".exe") {
                    use std::os::unix::fs::PermissionsExt;
                    if meta.permissions().mode() & 0o111 == 0 {
                        continue;
                    }
                }
                found.push((
                    name.to_ascii_lowercase().contains("-shipping"),
                    meta.len(),
                    entry.path(),
                ));
            }
        }
        if remaining == 0 {
            break;
        }
    }
    found.sort_unstable_by(|a, b| b.cmp(a));
    found.into_iter().map(|(_, _, path)| path).collect()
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

    #[test]
    fn game_paths_only_use_size_when_metadata_and_config_are_unusable() {
        let dir = std::env::temp_dir().join(format!("marquee-steam-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        let root = dir.canonicalize().unwrap();
        let official = root.join("bin").join("Game.exe");
        let manual = root.join("Custom.exe");
        let helper = root.join("LargeTool.exe");
        std::fs::write(&official, [0; 8]).unwrap();
        std::fs::write(root.join("Game.exe"), [0; 16]).unwrap();
        std::fs::write(&manual, [0; 32]).unwrap();
        std::fs::write(&helper, [0; 512]).unwrap();
        std::fs::create_dir(root.join("Directory.exe")).unwrap();
        let known = ["bin/Game.exe".into(), "Directory.exe".into()];
        assert_eq!(
            select_game_paths(&root, &known, Some("game.exe")),
            std::slice::from_ref(&official)
        );
        assert_eq!(
            select_game_paths(&root, &known, Some("custom.exe")),
            [official, manual.clone()]
        );
        assert_eq!(select_game_paths(&root, &[], Some("Custom.exe")), [manual]);
        assert_eq!(
            select_game_paths(&root, &["Missing.exe".into()], Some("Stale.exe")),
            [helper]
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unreal_only_replaces_the_matching_stub_with_its_shipping_binary() {
        let dir = std::env::temp_dir().join(format!("marquee-steam-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(dir.join("Binaries/Win64")).unwrap();
        let root = dir.canonicalize().unwrap();
        let bin = root.join("Binaries").join("Win64");
        let shipping = bin.join("Game-Win64-Shipping.exe");
        std::fs::write(root.join("Game.exe"), [0; 16]).unwrap();
        std::fs::write(bin.join("Other-Win64-Shipping.exe"), [0; 512]).unwrap();
        std::fs::write(&shipping, [0; 32]).unwrap();
        assert_eq!(
            select_game_paths(&root, &["Game.exe".into()], Some("Game.exe")),
            std::slice::from_ref(&shipping)
        );
        assert_eq!(select_game_paths(&root, &[], Some("game.exe")), [shipping]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn nested_game_beats_launcher_and_metadata_beats_size() {
        let dir = std::env::temp_dir().join(format!("marquee-steam-{}", uuid::Uuid::new_v4()));
        let bin = dir.join("Game/Binaries/Win64");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(dir.join("Launcher.exe"), [0; 512]).unwrap();
        std::fs::write(bin.join("CrashReportClient.exe"), [0; 256]).unwrap();
        std::fs::write(bin.join("Game-Win64-Shipping.exe"), [0; 64]).unwrap();
        std::fs::write(dir.join("Real.exe"), [0; 32]).unwrap();
        assert_eq!(guess_exe(&dir, &[]), "Game-Win64-Shipping.exe");
        assert_eq!(
            guess_exe(&dir, &["Launcher.exe".into(), "Real.exe".into()]),
            "Real.exe"
        );
        std::fs::remove_dir_all(dir).unwrap();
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
        assert_eq!(
            library_key(Path::new("D:/SteamLibrary/")),
            library_key(Path::new(r"d:\steamlibrary"))
        );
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
