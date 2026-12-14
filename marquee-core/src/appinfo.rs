//! Reads Windows launch paths and per-game library-art metadata out of Steam's local `appcache/appinfo.vdf`:
//! logo placement plus the hashed CDN paths (`<sha1>/<file>`) that newer titles
//! publish their art under instead of the classic fixed URLs.
//!
//! The file is binary VDF. Three on-disk versions exist: v27, v28 (adds a second
//! hash to each app entry), and v29 (keys become u32 indices into a string table
//! at the end of the file). Anything unknown parses to `None` and callers fall
//! back to a default logo placement, so a future format bump degrades gracefully.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pin {
    BottomLeft,
    UpperCenter,
    CenterCenter,
    BottomCenter,
}

#[derive(Clone, Copy, Debug)]
pub struct LogoPosition {
    pub pinned: Pin,
    /// Logo bounding box as a percentage of the hero's width / height.
    pub width_pct: f32,
    pub height_pct: f32,
}

/// Hashed library-art paths from `library_assets_full`, each a `<sha1>/<file>`
/// path relative to `store_item_assets/steam/apps/<appid>/` on the shared CDN.
/// Vectors are ordered best-candidate-first and may be empty (older titles keep
/// their art at the classic fixed URLs instead).
#[derive(Default, Debug)]
pub struct LibraryAssets {
    pub logo_position: Option<LogoPosition>,
    /// Portrait cover (`library_capsule`): 1x first, then 2x.
    pub capsule: Vec<String>,
    /// Banner key art (`library_hero`): 1x first, then 2x.
    pub hero: Vec<String>,
    /// Logo overlay (`library_logo`): 2x first — compositing wants the big one.
    pub logo: Vec<String>,
    /// Wide header (`library_header`): 1x first, then 2x.
    pub header: Vec<String>,
}

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::SystemTime;

const MAX_APPINFO_BYTES: u64 = 256 * 1024 * 1024;

struct AppInfoCache {
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    strings: Option<Vec<String>>,
    offsets: HashMap<u32, (usize, usize)>,
    data: Vec<u8>,
}

static APPINFO_CACHE: Mutex<Option<AppInfoCache>> = Mutex::new(None);

fn parse_header_and_strings(data: &[u8]) -> Option<(usize, usize, Option<Vec<&str>>)> {
    let mut c = Cur::new(data);
    let version = match c.u32()? {
        MAGIC_V27 => 27,
        MAGIC_V28 => 28,
        MAGIC_V29 => 29,
        _ => return None,
    };
    let _universe = c.u32()?;
    let strings = if version >= 29 {
        let off = usize::try_from(c.i64()?).ok()?;
        Some(read_string_table(data.get(off..)?)?)
    } else {
        None
    };
    let header_len = if version >= 28 { 60 } else { 40 };
    Some((c.pos, header_len, strings))
}

impl AppInfoCache {
    fn build(path: PathBuf, len: u64, modified: Option<SystemTime>, data: Vec<u8>) -> Option<Self> {
        let (start_pos, header_len, strings_ref) = parse_header_and_strings(&data)?;
        let strings = strings_ref.map(|v| v.into_iter().map(str::to_owned).collect());
        let mut c = Cur {
            b: &data,
            pos: start_pos,
        };
        let mut offsets = HashMap::new();
        while let Some(id) = c.u32() {
            if id == 0 {
                break;
            }
            let Some(size) = c.u32() else { break };
            let entry_start = c.pos;
            let Some(vdf_start) = entry_start.checked_add(header_len) else {
                break;
            };
            let Some(vdf_end) = entry_start.checked_add(size as usize) else {
                break;
            };
            if vdf_end > data.len() {
                break;
            }
            offsets.insert(id, (vdf_start, vdf_end));
            c.pos = vdf_end;
        }
        Some(Self {
            path,
            len,
            modified,
            strings,
            offsets,
            data,
        })
    }

    fn get(&self, appid: u32) -> Option<Vec<(String, V)>> {
        let &(start, end) = self.offsets.get(&appid)?;
        let vdf = self.data.get(start..end)?;
        parse_map(&mut Cur::new(vdf), self.strings.as_deref(), 0)
    }
}

pub fn library_assets(appid: u32) -> Option<LibraryAssets> {
    assets_from_root(&app_root(appid)?)
}

pub(crate) fn launch_paths(appid: u32) -> Vec<PathBuf> {
    app_root(appid)
        .as_deref()
        .map(windows_launch_paths)
        .unwrap_or_default()
}

fn windows_launch_paths(root: &[(String, V)]) -> Vec<PathBuf> {
    use std::path::Component;
    let Some(entries) = get(root, "appinfo")
        .and_then(as_map)
        .and_then(|m| get(m, "config"))
        .and_then(as_map)
        .and_then(|m| get(m, "launch"))
        .and_then(as_map)
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|(_, value)| {
            let entry = as_map(value)?;
            let os = get(entry, "config")
                .and_then(as_map)
                .and_then(|m| str_of(m, "oslist"));
            if os.is_some_and(|s| {
                !s.split(',')
                    .any(|v| v.trim().eq_ignore_ascii_case("windows"))
            }) {
                return None;
            }
            let path = PathBuf::from(str_of(entry, "executable")?.trim().trim_matches('"'));
            (path
                .components()
                .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
                && path.extension()?.eq_ignore_ascii_case("exe"))
            .then_some(path)
        })
        .collect()
}

fn app_root(appid: u32) -> Option<Vec<(String, V)>> {
    let root = crate::steam::steam_root()?;
    let path = root.join("appcache").join("appinfo.vdf");
    let meta = std::fs::metadata(&path).ok()?;
    let len = meta.len();
    if len > MAX_APPINFO_BYTES {
        log::warn!("appinfo.vdf exceeds {MAX_APPINFO_BYTES} bytes; skipping");
        return None;
    }
    let modified = meta.modified().ok();
    {
        let guard = APPINFO_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cache) = guard.as_ref() {
            if cache.path == path && cache.len == len && cache.modified == modified {
                return cache.get(appid);
            }
        }
    }
    let data = std::fs::read(&path).ok()?;
    let cache = AppInfoCache::build(path, len, modified, data)?;
    let out = cache.get(appid);
    let mut guard = APPINFO_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *guard = Some(cache);
    out
}

const MAGIC_V27: u32 = 0x0756_4427;
const MAGIC_V28: u32 = 0x0756_4428;
const MAGIC_V29: u32 = 0x0756_4429;

#[cfg(test)]
fn parse_logo_position(data: &[u8], appid: u32) -> Option<LogoPosition> {
    parse_library_assets(data, appid)?.logo_position
}

#[cfg(test)]
fn parse_library_assets(data: &[u8], appid: u32) -> Option<LibraryAssets> {
    let (start_pos, header_len, strings) = parse_header_and_strings(data)?;
    let mut c = Cur {
        b: data,
        pos: start_pos,
    };
    // App entry: appid, size, then fixed header fields, then this app's binary
    // VDF; `size` counts everything after itself. A zero appid terminates.
    loop {
        let id = c.u32()?;
        if id == 0 {
            return None;
        }
        let size = c.u32()? as usize;
        let entry_start = c.pos;
        if id != appid {
            c.seek(entry_start.checked_add(size)?)?;
            continue;
        }
        let vdf = data.get(entry_start.checked_add(header_len)?..entry_start.checked_add(size)?)?;
        let root = parse_map(&mut Cur::new(vdf), strings.as_deref(), 0)?;
        return assets_from_root(&root);
    }
}

fn read_string_table(table: &[u8]) -> Option<Vec<&str>> {
    let mut c = Cur::new(table);
    let count = c.u32()? as usize;
    let mut out = Vec::with_capacity(count.min(1 << 20));
    for _ in 0..count {
        out.push(c.cstr()?);
    }
    Some(out)
}

fn assets_from_root(root: &[(String, V)]) -> Option<LibraryAssets> {
    let common = get(root, "appinfo")
        .and_then(as_map)
        .and_then(|m| get(m, "common"))
        .and_then(as_map)?;
    let full = get(common, "library_assets_full").and_then(as_map);

    let logo_position = full
        .and_then(|m| get(m, "library_logo"))
        .and_then(as_map)
        .and_then(|m| get(m, "logo_position"))
        .or_else(|| {
            get(common, "library_assets")
                .and_then(as_map)
                .and_then(|m| get(m, "logo_position"))
        })
        .and_then(as_map)
        .and_then(logo_position_of);

    // Each asset holds "image" / "image2x" maps keyed by language; prefer english,
    // else take whatever ships first. Values are "<sha1>/<file>" CDN paths.
    let paths = |asset: &str, sizes: &[&str]| -> Vec<String> {
        let Some(a) = full.and_then(|m| get(m, asset)).and_then(as_map) else {
            return Vec::new();
        };
        sizes
            .iter()
            .filter_map(|size| {
                let langs = get(a, size).and_then(as_map)?;
                str_of(langs, "english")
                    .or_else(|| {
                        langs.iter().find_map(|(_, v)| match v {
                            V::S(s) => Some(s.as_str()),
                            _ => None,
                        })
                    })
                    .map(str::to_owned)
            })
            .collect()
    };

    Some(LibraryAssets {
        logo_position,
        capsule: paths("library_capsule", &["image", "image2x"]),
        hero: paths("library_hero", &["image", "image2x"]),
        logo: paths("library_logo", &["image2x", "image"]),
        header: paths("library_header", &["image", "image2x"]),
    })
}

fn logo_position_of(lp: &[(String, V)]) -> Option<LogoPosition> {
    let pinned = match str_of(lp, "pinned_position")?.to_ascii_lowercase().as_str() {
        "bottomleft" => Pin::BottomLeft,
        "uppercenter" => Pin::UpperCenter,
        "bottomcenter" => Pin::BottomCenter,
        _ => Pin::CenterCenter,
    };
    Some(LogoPosition {
        pinned,
        width_pct: num_of(lp, "width_pct")?,
        height_pct: num_of(lp, "height_pct")?,
    })
}

enum V {
    S(String),
    F(f32),
    I(u32),
    U(u64),
    M(Vec<(String, V)>),
}

fn get<'v>(m: &'v [(String, V)], key: &str) -> Option<&'v V> {
    m.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v)
}

fn as_map(v: &V) -> Option<&[(String, V)]> {
    match v {
        V::M(m) => Some(m),
        _ => None,
    }
}

fn str_of<'v>(m: &'v [(String, V)], key: &str) -> Option<&'v str> {
    match get(m, key)? {
        V::S(s) => Some(s),
        _ => None,
    }
}

/// Percentages are usually VDF strings ("50.000000") but tolerate numeric nodes.
fn num_of(m: &[(String, V)], key: &str) -> Option<f32> {
    match get(m, key)? {
        V::S(s) => s.trim().parse().ok(),
        V::F(f) => Some(*f),
        V::I(i) => Some(*i as f32),
        V::U(u) => Some(*u as f32),
        V::M(_) => None,
    }
}

/// One binary-VDF map body: `type key value` nodes until an 0x08 terminator.
/// Unknown node types abort the whole parse rather than guessing at lengths.
fn parse_map<S: AsRef<str>>(
    c: &mut Cur,
    strings: Option<&[S]>,
    depth: u32,
) -> Option<Vec<(String, V)>> {
    if depth > 32 {
        return None;
    }
    let mut out = Vec::new();
    loop {
        let t = c.u8()?;
        if t == 0x08 {
            return Some(out);
        }
        let key = match strings {
            Some(table) => table.get(c.u32()? as usize)?.as_ref().to_string(),
            None => c.cstr()?.to_string(),
        };
        let v = match t {
            0x00 => V::M(parse_map(c, strings, depth + 1)?),
            0x01 => V::S(c.cstr()?.to_string()),
            0x02 | 0x06 => V::I(c.u32()?),
            0x03 => V::F(f32::from_le_bytes(c.take(4)?.try_into().ok()?)),
            0x07 | 0x0A => V::U(u64::from_le_bytes(c.take(8)?.try_into().ok()?)),
            _ => return None,
        };
        out.push((key, v));
    }
}

struct Cur<'a> {
    b: &'a [u8],
    pos: usize,
}

impl<'a> Cur<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4)?.try_into().ok().map(u32::from_le_bytes)
    }
    fn i64(&mut self) -> Option<i64> {
        self.take(8)?.try_into().ok().map(i64::from_le_bytes)
    }
    #[cfg(test)]
    fn seek(&mut self, pos: usize) -> Option<()> {
        (pos <= self.b.len()).then(|| self.pos = pos)
    }
    fn cstr(&mut self) -> Option<&'a str> {
        let rest = self.b.get(self.pos..)?;
        let end = rest.iter().position(|&b| b == 0)?;
        self.pos += end + 1;
        std::str::from_utf8(&rest[..end]).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node_str(out: &mut Vec<u8>, key: &str, val: &str) {
        out.push(0x01);
        out.extend_from_slice(key.as_bytes());
        out.push(0);
        out.extend_from_slice(val.as_bytes());
        out.push(0);
    }

    fn map_open(out: &mut Vec<u8>, key: &str) {
        out.push(0x00);
        out.extend_from_slice(key.as_bytes());
        out.push(0);
    }

    /// appinfo -> common -> library_assets -> logo_position vdf body (v27/v28 keys).
    fn sample_vdf() -> Vec<u8> {
        let mut v = Vec::new();
        map_open(&mut v, "appinfo");
        map_open(&mut v, "common");
        map_open(&mut v, "library_assets");
        map_open(&mut v, "logo_position");
        node_str(&mut v, "pinned_position", "BottomLeft");
        node_str(&mut v, "width_pct", "38.5");
        node_str(&mut v, "height_pct", "60.000000");
        v.push(0x08); // logo_position
        v.push(0x08); // library_assets
        v.push(0x08); // common
        v.push(0x08); // appinfo
        v.push(0x08); // body terminator
        v
    }

    fn v28_file(appid: u32, vdf: &[u8]) -> Vec<u8> {
        let mut f = Vec::new();
        f.extend_from_slice(&MAGIC_V28.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes()); // universe
        f.extend_from_slice(&appid.to_le_bytes());
        f.extend_from_slice(&((60 + vdf.len()) as u32).to_le_bytes());
        f.extend_from_slice(&[0u8; 60]); // infoState..hashes
        f.extend_from_slice(vdf);
        f.extend_from_slice(&0u32.to_le_bytes()); // sentinel
        f
    }

    #[test]
    fn only_relative_windows_launch_paths_are_candidates() {
        let mut v = Vec::new();
        for key in ["appinfo", "config", "launch"] {
            map_open(&mut v, key);
        }
        for (i, exe, os) in [
            ("0", "linux.exe", "linux"),
            ("1", "../escape.exe", "windows"),
            ("2", "Game/Binaries/Game.exe", "windows,macos"),
            ("3", "setup.bat", "windows"),
        ] {
            map_open(&mut v, i);
            node_str(&mut v, "executable", exe);
            map_open(&mut v, "config");
            node_str(&mut v, "oslist", os);
            v.extend([8, 8]);
        }
        v.extend([8; 4]);
        let file = v28_file(620, &v);
        let cache = AppInfoCache::build(PathBuf::new(), file.len() as u64, None, file).unwrap();
        assert_eq!(
            windows_launch_paths(&cache.get(620).unwrap()),
            [PathBuf::from("Game/Binaries/Game.exe")]
        );
    }

    #[test]
    fn parses_v28_logo_position() {
        let file = v28_file(620, &sample_vdf());
        let lp = parse_logo_position(&file, 620).unwrap();
        assert_eq!(lp.pinned, Pin::BottomLeft);
        assert!((lp.width_pct - 38.5).abs() < 0.01);
        assert!((lp.height_pct - 60.0).abs() < 0.01);
        assert!(parse_logo_position(&file, 999).is_none());
    }

    #[test]
    fn parses_v29_string_table_keys() {
        let keys = [
            "appinfo",
            "common",
            "library_assets_full",
            "library_logo",
            "logo_position",
            "pinned_position",
            "width_pct",
            "height_pct",
        ];
        let idx = |k: &str| keys.iter().position(|x| *x == k).unwrap() as u32;
        let mut vdf = Vec::new();
        let map_open = |out: &mut Vec<u8>, key: &str| {
            out.push(0x00);
            out.extend_from_slice(&idx(key).to_le_bytes());
        };
        let node_str = |out: &mut Vec<u8>, key: &str, val: &str| {
            out.push(0x01);
            out.extend_from_slice(&idx(key).to_le_bytes());
            out.extend_from_slice(val.as_bytes());
            out.push(0);
        };
        map_open(&mut vdf, "appinfo");
        map_open(&mut vdf, "common");
        map_open(&mut vdf, "library_assets_full");
        map_open(&mut vdf, "library_logo");
        map_open(&mut vdf, "logo_position");
        node_str(&mut vdf, "pinned_position", "UpperCenter");
        node_str(&mut vdf, "width_pct", "45");
        node_str(&mut vdf, "height_pct", "80");
        vdf.extend_from_slice(&[0x08; 6]);

        let mut f = Vec::new();
        f.extend_from_slice(&MAGIC_V29.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes());
        let table_off_pos = f.len();
        f.extend_from_slice(&0i64.to_le_bytes()); // patched below
        f.extend_from_slice(&730u32.to_le_bytes());
        f.extend_from_slice(&((60 + vdf.len()) as u32).to_le_bytes());
        f.extend_from_slice(&[0u8; 60]);
        f.extend_from_slice(&vdf);
        f.extend_from_slice(&0u32.to_le_bytes());
        let table_off = f.len() as i64;
        f[table_off_pos..table_off_pos + 8].copy_from_slice(&table_off.to_le_bytes());
        f.extend_from_slice(&(keys.len() as u32).to_le_bytes());
        for k in keys {
            f.extend_from_slice(k.as_bytes());
            f.push(0);
        }

        let lp = parse_logo_position(&f, 730).unwrap();
        assert_eq!(lp.pinned, Pin::UpperCenter);
        assert!((lp.width_pct - 45.0).abs() < 0.01);
        assert!((lp.height_pct - 80.0).abs() < 0.01);
    }

    #[test]
    fn rejects_unknown_magic_and_missing_position() {
        assert!(parse_logo_position(&[0u8; 16], 620).is_none());
        let mut vdf = Vec::new();
        map_open(&mut vdf, "appinfo");
        vdf.push(0x08);
        vdf.push(0x08);
        assert!(parse_logo_position(&v28_file(620, &vdf), 620).is_none());
    }

    #[test]
    fn parses_v27_header_and_full_assets_with_english_preference() {
        let mut vdf = Vec::new();
        map_open(&mut vdf, "appinfo");
        map_open(&mut vdf, "common");
        map_open(&mut vdf, "library_assets_full");
        map_open(&mut vdf, "library_capsule");
        map_open(&mut vdf, "image");
        node_str(&mut vdf, "french", "fr/capsule.jpg");
        node_str(&mut vdf, "english", "en/capsule.jpg");
        vdf.push(0x08); // image
        map_open(&mut vdf, "image2x");
        node_str(&mut vdf, "english", "en/capsule_2x.jpg");
        vdf.push(0x08); // image2x
        vdf.push(0x08); // library_capsule
        map_open(&mut vdf, "library_hero");
        map_open(&mut vdf, "image");
        node_str(&mut vdf, "japanese", "jp/hero.jpg");
        vdf.push(0x08); // image
        vdf.push(0x08); // library_hero
        vdf.push(0x08); // library_assets_full
        vdf.push(0x08); // common
        vdf.push(0x08); // appinfo
        vdf.push(0x08); // body

        let mut f = Vec::new();
        f.extend_from_slice(&MAGIC_V27.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes());
        f.extend_from_slice(&440u32.to_le_bytes());
        f.extend_from_slice(&((40 + vdf.len()) as u32).to_le_bytes());
        f.extend_from_slice(&[0u8; 40]); // v27 header
        f.extend_from_slice(&vdf);
        f.extend_from_slice(&0u32.to_le_bytes());

        let assets = parse_library_assets(&f, 440).unwrap();
        assert_eq!(assets.capsule, vec!["en/capsule.jpg", "en/capsule_2x.jpg"]);
        assert_eq!(assets.hero, vec!["jp/hero.jpg"]);

        // Truncated file fails gracefully.
        assert!(parse_library_assets(&f[..f.len() / 2], 440).is_none());
    }

    #[test]
    #[ignore = "reads the local Steam install's appinfo.vdf; run with -- --ignored"]
    fn live_appinfo_smoke() {
        let Some(root) = crate::steam::steam_root() else {
            eprintln!("no Steam install; skipping");
            return;
        };
        let path = root.join("appcache").join("appinfo.vdf");
        let data = std::fs::read(&path).expect("read appinfo.vdf");
        let mut c = Cur::new(&data);
        let magic = c.u32().unwrap();
        eprintln!("appinfo.vdf magic {magic:#010x}, {} bytes", data.len());
        // Walk every entry looking for parseable logo positions.
        let (mut total, mut with_logo) = (0u32, 0u32);
        for g in crate::steam::installed_games(&[]) {
            total += 1;
            if let Some(lp) = parse_logo_position(&data, g.appid) {
                with_logo += 1;
                eprintln!(
                    "{} ({}): {:?} {}x{}",
                    g.name, g.appid, lp.pinned, lp.width_pct, lp.height_pct
                );
            }
        }
        eprintln!("{with_logo}/{total} installed games have logo_position");
        assert!(
            total == 0 || with_logo > 0,
            "expected at least one parseable logo_position"
        );
    }
}
