//! Pure, cross-platform folder-scan engine that detects spice2x and segatools
//! game directories. No UI, no config — just filesystem walking so it can be
//! unit-tested in temp dirs on any platform.

use crate::library::series_info;
use crate::segatools;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FoundKind {
    Spice2x,
    Segatools,
}

#[derive(Clone, Debug)]
pub struct FoundGame {
    pub kind: FoundKind,
    pub folder: PathBuf,
    pub exe: String,
    pub name: String,
}

/// Directories that are never game roots themselves — pruned during the walk.
/// (`contents`/`app`/`bin`/`package` are NOT pruned: some games live inside one,
/// and the parent-with-spice is detected first anyway, so normal spice layouts
/// never descend into them.)
const NOISE_DIRS: &[&str] = &["modules", "amfs", "appdata"];

pub fn scan_root(root: &Path, max_depth: usize) -> Vec<FoundGame> {
    let mut out = Vec::new();
    walk(root, max_depth, &mut out);
    out
}

fn walk(dir: &Path, depth_left: usize, out: &mut Vec<FoundGame>) {
    if let Some((kind, exe)) = detect_dir(dir) {
        let name = extract_name(dir, kind);
        out.push(FoundGame {
            kind,
            folder: dir.to_path_buf(),
            exe,
            name,
        });
        return; // detected — do not recurse further
    }
    if depth_left == 0 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut children: Vec<PathBuf> = Vec::new();
    for e in rd.flatten() {
        let path = e.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        #[cfg(windows)]
        let is_reparse = {
            use std::os::windows::fs::MetadataExt;
            (meta.file_attributes() & 0x0400) != 0
        };
        #[cfg(not(windows))]
        let is_reparse = false;
        if meta.file_type().is_symlink() || is_reparse || !meta.is_dir() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if NOISE_DIRS.contains(&name.to_ascii_lowercase().as_str()) {
            continue;
        }
        children.push(path);
    }
    children.sort();
    for c in children {
        walk(&c, depth_left - 1, out);
    }
}

/// Game identity markers from spice2x `games/io.cpp` `file_hints` plus
/// `launcher/launcher.cpp` auto-detect extras. Each inner slice is an AND-group;
/// any matching group identifies a spice game root (mirrors spicecfg hint checks).
const SPICE_FILE_HINTS: &[&[&str]] = &[
    &["bsch.dll"],
    &["popn.dll", "pdh.dll"],
    &["beatstream.dll"],
    &["beatstream1.dll"],
    &["beatstream2.dll"],
    &["ddr.dll"],
    &["mdxja_945.dll"],
    &["mdxja_hm65.dll"],
    &["arkmdxp3.dll"],
    &["arkmdxp4.dll"],
    &["arkmdxbio2.dll"],
    &["arkkdm.dll"],
    &["gdxg.dll"],
    &["bm2dx.dll"],
    &["jubeat.dll"],
    &["launch.dll"],
    &["museca.dll"],
    &["nostalgia.dll"],
    &["popn19.dll"],
    &["popn20.dll"],
    &["popn21.dll"],
    &["popn22.dll"],
    &["popn23.dll"],
    &["popn24.dll"],
    &["popn25.dll"],
    &["popn.dll", "libaio-iob2_video.dll"],
    &["client.dll"],
    &["reflecbeat.dll"],
    &["shogi_engine.dll"],
    &["jgt.dll"],
    &["gamekgg.dll"],
    &["soundvoltex.dll"],
    &["allinone.dll"],
    &["arkmmd.dll"],
    &["arkklp.dll"],
    &["scotto.dll"],
    &["superstep.dll"],
    &["weac12_bootstrap_release.dll"],
    &["arknck.dll"],
    &["arkndd.dll"],
    &["arko26.dll"],
    &["arkjc9.dll"],
    &["game/bsac_app.exe"],
    &["game/chaseproject.exe"],
    &["game/uks.exe"],
    &["game/MFGClient_Data"],
    &["game/svm.exe"],
    &["system.dll", "data/mfc.ini"],
];

const EA3_CONFIGS: &[&str] = &[
    "prop/ea3-config.xml",
    "prop/ea3-cfg.xml",
    "prop/ea3-config-1.xml",
    "prop/ea3-config-2.xml",
    "prop/eamuse-config.xml",
    "dev/ea3-config.xml",
    "ea3-config.xml",
];

/// spicecfg checks `.`, `modules/`, and `contents/` for each hint path.
fn spice_hint_exists(dir: &Path, rel: &str, has_modules: bool, has_contents: bool) -> bool {
    let dir_hint = rel.ends_with("_Data");
    for (base, exists) in [
        ("", true),
        ("modules", has_modules),
        ("contents", has_contents),
    ] {
        if !exists {
            continue;
        }
        let p = if base.is_empty() {
            dir.join(rel)
        } else {
            dir.join(base).join(rel)
        };
        if dir_hint {
            if p.is_dir() {
                return true;
            }
        } else if p.is_file() {
            return true;
        }
    }
    false
}

fn has_spice_file_hint(dir: &Path) -> bool {
    let has_modules = dir.join("modules").is_dir();
    let has_contents = dir.join("contents").is_dir();
    SPICE_FILE_HINTS.iter().any(|group| {
        group
            .iter()
            .all(|rel| spice_hint_exists(dir, rel, has_modules, has_contents))
    })
}

fn has_spice_boot_config(dir: &Path) -> bool {
    find_ea3(dir).is_some() || dir.join("prop/avs-config.xml").is_file()
}

/// Classify a single directory. Shared with the add-game editor polish.
pub fn detect_dir(dir: &Path) -> Option<(FoundKind, String)> {
    // spice2x: exe present, or game DLL/file-hint match, or ea3/avs boot config.
    if dir.join("spice64.exe").is_file()
        || (cfg!(target_os = "linux") && dir.join("spice64").is_file())
    {
        return Some((FoundKind::Spice2x, "spice64.exe".to_string()));
    }
    if dir.join("spice.exe").is_file() || (cfg!(target_os = "linux") && dir.join("spice").is_file())
    {
        return Some((FoundKind::Spice2x, "spice.exe".to_string()));
    }
    if has_spice_file_hint(dir) || has_spice_boot_config(dir) {
        // No spice exe yet — record with the default; updater sync drops it in.
        return Some((FoundKind::Spice2x, "spice64.exe".to_string()));
    }
    // segatools: an ini plus at least one .bat.
    if segatools::has_ini(dir) {
        if let Some(bat) = pick_bat(dir) {
            return Some((FoundKind::Segatools, bat));
        }
    }
    None
}

fn pick_bat(dir: &Path) -> Option<String> {
    let mut bats: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bat")))
        .collect();
    if bats.is_empty() {
        return None;
    }
    if let Some(start) = bats.iter().find(|p| {
        p.file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.to_lowercase().contains("start"))
    }) {
        return Some(start.to_string_lossy().into_owned());
    }
    bats.sort_by_key(|p| {
        p.file_name()
            .map(|n| n.to_string_lossy().len())
            .unwrap_or(usize::MAX)
    });
    Some(bats[0].to_string_lossy().into_owned())
}

fn find_ea3(dir: &Path) -> Option<PathBuf> {
    for rel in EA3_CONFIGS {
        let p = dir.join(rel);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Generic container directory names that carry no game identity — when a
/// detected folder is named one of these, the parent's name is more meaningful.
const GENERIC_CONTAINERS: &[&str] = &["app", "bin", "content", "contents", "package"];

fn is_container(name: &str) -> bool {
    GENERIC_CONTAINERS.contains(&name.to_ascii_lowercase().as_str())
}

/// Display name for a scanned folder, tidied (`_`/`-` → spaces, runs collapsed).
/// Walks up past generic container dirs (`contents`, `App\bin`, …) so e.g.
/// `P:\WACCA\App\bin` → `WACCA`, stopping at the first meaningful ancestor (or
/// the leaf itself if every ancestor up to the root is generic).
pub fn leaf_name(dir: &Path) -> String {
    let mut cur = dir;
    loop {
        let Some(name) = cur.file_name().and_then(|n| n.to_str()) else {
            return "Game".to_string();
        };
        if !is_container(name) {
            return tidy(name);
        }
        match cur.parent() {
            Some(p) if p.file_name().is_some() => cur = p,
            _ => return tidy(name), // no meaningful ancestor — keep the leaf
        }
    }
}

fn tidy(s: &str) -> String {
    s.replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn extract_name(dir: &Path, kind: FoundKind) -> String {
    let leaf = leaf_name(dir);
    if kind == FoundKind::Spice2x && is_generic_leaf(&leaf) {
        if let Some(model) = find_ea3(dir).and_then(|p| read_model(&p)) {
            let (label, _) = series_info(&model);
            let fallback: String = model
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_uppercase()
                .chars()
                .take(10)
                .collect();
            if label != fallback {
                return label; // model mapped to a known series
            }
        }
    }
    leaf
}

fn is_generic_leaf(leaf: &str) -> bool {
    let l = leaf.trim().to_lowercase();
    l.is_empty()
        || l == "contents"
        || l == "game"
        || l.chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == ' ')
}

fn read_model(path: &Path) -> Option<String> {
    use std::io::Read;
    let f = std::fs::File::open(path).ok()?;
    let mut bytes = Vec::new();
    f.take(1024 * 1024).read_to_end(&mut bytes).ok()?;
    parse_model(&String::from_utf8_lossy(&bytes))
}

/// Substring-parse the first `<model ...>CODE</model>`. Lossy and defensive:
/// tolerates tag attributes, whitespace, and garbage bytes.
fn parse_model(text: &str) -> Option<String> {
    let open = text.find("<model")?;
    let after = &text[open + "<model".len()..];
    let gt = after.find('>')?;
    let rest = &after[gt + 1..];
    let end = rest.find("</model>")?;
    let model: String = rest[..end]
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    (!model.is_empty() && model.len() <= 8).then_some(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "mq_scan_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(p: &Path) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"").unwrap();
    }

    #[test]
    fn detects_spice_by_exe() {
        let d = temp_dir("spice_exe");
        touch(&d.join("spice64.exe"));
        let (kind, exe) = detect_dir(&d).unwrap();
        assert_eq!(kind, FoundKind::Spice2x);
        assert_eq!(exe, "spice64.exe");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_spice_by_game_dll_in_modules() {
        let d = temp_dir("spice_dll");
        touch(&d.join("modules/bm2dx.dll"));
        let (kind, exe) = detect_dir(&d).unwrap();
        assert_eq!(kind, FoundKind::Spice2x);
        assert_eq!(exe, "spice64.exe");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detects_spice_by_ea3_config() {
        let d = temp_dir("spice_ea3");
        std::fs::create_dir_all(d.join("prop")).unwrap();
        std::fs::write(d.join("prop/ea3-config.xml"), "<model>LDJ</model>").unwrap();
        let (kind, exe) = detect_dir(&d).unwrap();
        assert_eq!(kind, FoundKind::Spice2x);
        assert_eq!(exe, "spice64.exe");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bare_layout_dirs_do_not_detect_spice() {
        for marker in ["modules", "prop", "plain_data", "data"] {
            let d = temp_dir(&format!("spice_bare_{marker}"));
            std::fs::create_dir_all(d.join(marker)).unwrap();
            assert!(detect_dir(&d).is_none(), "bare {marker}");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn detects_spice_by_kamunity_game_exe() {
        let d = temp_dir("spice_ccj");
        touch(&d.join("game/chaseproject.exe"));
        assert_eq!(detect_dir(&d).unwrap().0, FoundKind::Spice2x);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn segatools_prefers_start_bat() {
        let d = temp_dir("sega");
        std::fs::write(d.join("segatools.ini"), "[dns]\n").unwrap();
        std::fs::write(d.join("zzz.bat"), "").unwrap();
        std::fs::write(d.join("start.bat"), "").unwrap();
        let (kind, exe) = detect_dir(&d).unwrap();
        assert_eq!(kind, FoundKind::Segatools);
        assert!(exe.ends_with("start.bat"), "got {exe}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn segatools_shortest_bat_when_no_start() {
        let d = temp_dir("sega_short");
        std::fs::write(d.join("segatools.ini"), "[dns]\n").unwrap();
        std::fs::write(d.join("aaaaaaaa.bat"), "").unwrap();
        std::fs::write(d.join("go.bat"), "").unwrap();
        let (_, exe) = detect_dir(&d).unwrap();
        assert!(exe.ends_with("go.bat"), "got {exe}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn detected_dir_is_not_descended() {
        let d = temp_dir("nodesc");
        touch(&d.join("spice64.exe"));
        // a nested detectable dir that must be ignored
        touch(&d.join("sub/spice64.exe"));
        let found = scan_root(&d, 4);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].folder, d);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn depth_bound_respected() {
        let d = temp_dir("depth");
        let deep = d.join("a/b/c/d/e");
        std::fs::create_dir_all(&deep).unwrap();
        touch(&deep.join("spice64.exe"));
        assert!(
            scan_root(&d, 2).is_empty(),
            "should not reach depth 5 with bound 2"
        );
        assert_eq!(scan_root(&d, 5).len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn model_parse_handles_attributes_whitespace_garbage() {
        assert_eq!(parse_model("<model>LDJ</model>").as_deref(), Some("LDJ"));
        assert_eq!(
            parse_model("<model __type=\"str\">  KFC  </model>").as_deref(),
            Some("KFC")
        );
        assert_eq!(
            parse_model("junk\u{FFFD}<model>M\u{0}39</model>tail").as_deref(),
            Some("M39")
        );
        assert_eq!(parse_model("<model></model>"), None);
        assert_eq!(parse_model("<model>TOOLONGCODE</model>"), None);
        assert_eq!(parse_model("no tag here"), None);
    }

    #[test]
    fn generic_leaf_uses_series_label_from_model() {
        let d = temp_dir("naming");
        // version-ish leaf → generic → model label wins
        let game = d.join("2023083000");
        std::fs::create_dir_all(game.join("modules")).unwrap();
        std::fs::create_dir_all(game.join("prop")).unwrap();
        std::fs::write(game.join("prop/ea3-config.xml"), "<model>LDJ</model>").unwrap();
        let found = scan_root(&d, 3);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "IIDX");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn non_generic_leaf_keeps_tidied_name() {
        let d = temp_dir("keepleaf");
        let game = d.join("beatmania_IIDX_31");
        std::fs::create_dir_all(&game).unwrap();
        touch(&game.join("spice64.exe"));
        let found = scan_root(&d, 3);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "beatmania IIDX 31");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn container_leaf_walks_up_to_parent() {
        assert_eq!(leaf_name(Path::new("P:/JUBEAT/contents")), "JUBEAT");
        assert_eq!(leaf_name(Path::new("P:/ONGEKI/package")), "ONGEKI");
        assert_eq!(leaf_name(Path::new("P:/WACCA/App/bin")), "WACCA"); // two container layers
        assert_eq!(leaf_name(Path::new("P:/beatmania_IIDX")), "beatmania IIDX");
    }

    #[test]
    fn scan_names_game_in_container_dir_after_its_parent() {
        let d = temp_dir("container");
        // segatools game living in <root>/WACCA/App/bin
        let game = d.join("WACCA/App/bin");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(game.join("segatools.ini"), "[dns]\n").unwrap();
        std::fs::write(game.join("start.bat"), "").unwrap();
        let found = scan_root(&d, 5);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "WACCA");
        let _ = std::fs::remove_dir_all(&d);
    }
}
