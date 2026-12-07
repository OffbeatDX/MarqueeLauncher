//! The version both apps carry, worked out by their build scripts.
//!
//! A release is numbered `YYYY.M.D.count`: the date it was built (local time,
//! no leading zeros) and that day's release count, starting at 1. Nothing else
//! is a release number, so any two of them order by comparing the four parts
//! as numbers, which is what the driver's forward-only auto-update relies on
//! (`marquee_asio_admin::reg::BuildOrder`).
//!
//! Only a release build takes a number:
//!
//! - `MARQUEE_APP_VERSION` set: that number, checked, whatever the profile.
//!   CI makes a release's number once (from its tag) and gives it to every
//!   build, so two systems building either side of midnight cannot differ.
//! - `MARQUEE_RELEASE_BUILD=1` in a profile that inherits from `release`
//!   (`create-release.bat` sets it): the next number for today, kept in
//!   `slint-app/.build-version`. Building the same sources again keeps the
//!   number they already have, so the launcher and the tray app agree whichever
//!   build script runs first, and running the release twice doesn't use up two.
//! - Anything else (`cargo build`, `cargo test`, clippy, a plain
//!   `cargo build --release`) is `YYYY.M.D-dev`, counts nothing and writes
//!   nothing. Tests and quick builds used to take a number each, so the count
//!   said how often someone had compiled, not which release this was.
//!
//! `.build-version` (`date count fingerprint`) and `.app-version` (the last
//! release's number, read by `create-release.bat` and the release workflow)
//! sit in `slint-app/` and are git-ignored.

#![cfg_attr(not(test), warn(clippy::undocumented_unsafe_blocks))]

use std::path::{Path, PathBuf};

/// Gives a build its release number from outside.
pub const NUMBER_VAR: &str = "MARQUEE_APP_VERSION";
/// `1` asks a release-profile build to take the next number itself.
pub const RELEASE_VAR: &str = "MARQUEE_RELEASE_BUILD";

/// What the binaries, the zips and the tag are stamped with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    /// `2026.12.3.2`, or `2026.12.3-dev`.
    pub text: String,
    /// The four numbers of the Win32 version resource. A dev build's count is 0.
    pub parts: [u16; 4],
    pub release: bool,
}

impl Version {
    fn release(parts: [u16; 4]) -> Self {
        let [y, m, d, n] = parts;
        Version {
            text: format!("{y}.{m}.{d}.{n}"),
            parts,
            release: true,
        }
    }

    fn dev((y, m, d): (u16, u16, u16)) -> Self {
        Version {
            text: format!("{y}.{m}.{d}-dev"),
            parts: [y, m, d, 0],
            release: false,
        }
    }

    /// `parts` packed the way `VS_FIXEDFILEINFO` wants a version: 16 bits each.
    pub fn resource_number(&self) -> u64 {
        self.parts
            .iter()
            .fold(0u64, |acc, &p| (acc << 16) | u64::from(p))
    }
}

/// Read a release number: four dot-separated numbers `YYYY.M.D.count` with no
/// leading zeros, a month of 1 to 12, a day of 1 to 31 and a count of 1 to
/// 65535 (each part has to fit the 16 bits a version resource gives it).
///
/// Strict on purpose. The old build script took `MARQUEE_APP_VERSION` as it
/// came, so a tag named in another scheme (`v1.2.0`) produced a build that
/// sorted below every date-numbered one and could never update their driver.
pub fn parse(text: &str) -> Result<[u16; 4], String> {
    let bad = || format!("{text:?} is not a release number (YYYY.M.D.count, no leading zeros)");
    let parts: Vec<&str> = text.split('.').collect();
    let [y, m, d, n] = parts[..] else {
        return Err(bad());
    };
    let number = |p: &str, digits: std::ops::RangeInclusive<usize>| -> Option<u16> {
        let ok = digits.contains(&p.len())
            && p.bytes().all(|b| b.is_ascii_digit())
            && !p.starts_with('0');
        if ok {
            p.parse().ok()
        } else {
            None
        }
    };
    let (Some(y), Some(m), Some(d), Some(n)) = (
        number(y, 4..=4),
        number(m, 1..=2),
        number(d, 1..=2),
        number(n, 1..=5),
    ) else {
        return Err(bad());
    };
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return Err(bad());
    }
    Ok([y, m, d, n])
}

/// The version for the build script that calls this, which also gets the cargo
/// directives that make it run again when the answer could change. `workspace`
/// is the repo root. Panics, failing the build, on a number it can't accept:
/// a release must not go out under a version nothing can order.
pub fn app_version(workspace: &Path) -> Version {
    println!("cargo:rerun-if-env-changed={NUMBER_VAR}");
    println!("cargo:rerun-if-env-changed={RELEASE_VAR}");
    let given = std::env::var(NUMBER_VAR)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .map(|v| parse(&v).unwrap_or_else(|e| panic!("{NUMBER_VAR}: {e}")));
    let asked = std::env::var(RELEASE_VAR).is_ok_and(|v| v.trim() == "1");
    let release_profile = std::env::var("PROFILE").as_deref() == Ok("release");
    if asked && !release_profile && given.is_none() {
        println!(
            "cargo:warning={RELEASE_VAR}=1 ignored: not a release-profile build, so it is numbered as a dev build"
        );
    }
    if given.is_none() && !(asked && release_profile) {
        // A dev build is ranked by its date once it has a driver inside it
        // (`BuildOrder`), so that has to be the day the driver went in, not
        // the day this script happened to run last. The driver files are what
        // marquee-asio-admin's build script embeds.
        for var in DRIVER_VARS {
            println!("cargo:rerun-if-env-changed={var}");
            if let Some(path) = std::env::var_os(var).filter(|p| !p.is_empty()) {
                println!("cargo:rerun-if-changed={}", Path::new(&path).display());
            }
        }
        return Version::dev(local_date());
    }

    // A release. Everything that goes into the binaries decides its number, so
    // a change to any of it has to bring this script back.
    for root in source_roots(workspace) {
        println!("cargo:rerun-if-changed={}", root.display());
    }
    let state_dir = workspace.join("slint-app");
    let state_file = state_dir.join(".build-version");
    let saved = std::fs::read_to_string(&state_file).ok();
    let print = fingerprint(workspace);
    let parts = release_parts(given, saved.as_deref(), &print, local_date());
    let version = Version::release(parts);
    let [y, m, d, n] = parts;
    write_state(&state_file, &format!("{y}.{m}.{d} {n} {print}"));
    write_state(&state_dir.join(".app-version"), &version.text);
    version
}

/// The paths of the driver files `marquee-asio-admin`'s build script embeds.
const DRIVER_VARS: [&str; 4] = [
    "MARQUEE_ASIO_DLL_X64",
    "MARQUEE_ASIO_DLL_X86",
    "MARQUEE_ASIO_HOST_X64",
    "MARQUEE_ASIO_HOST_X86",
];

/// A release's number: the one given from outside, else the one these sources
/// already have (`saved` is `.build-version`, `print` their fingerprint), else
/// the next for `today`.
fn release_parts(
    given: Option<[u16; 4]>,
    saved: Option<&str>,
    print: &str,
    today: (u16, u16, u16),
) -> [u16; 4] {
    if let Some(parts) = given {
        return parts;
    }
    if let Some(kept) = same_sources(saved, print) {
        return kept;
    }
    let (y, m, d) = today;
    [y, m, d, next_count(saved, &format!("{y}.{m}.{d}"))]
}

/// Both build scripts write these, possibly at once, so each write lands whole
/// (temp file, then rename) and identical content is left alone: touching
/// `.app-version` for nothing would only send watchers of it round again.
fn write_state(path: &Path, content: &str) {
    if std::fs::read_to_string(path).is_ok_and(|old| old == content) {
        return;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let written = std::fs::write(&tmp, content).and_then(|()| std::fs::rename(&tmp, path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        panic!("couldn't write {}: {e}", path.display());
    }
}

/// The release recorded in `.build-version` (`YYYY.M.D count fingerprint`),
/// when it was made from the sources fingerprinted `print`.
fn same_sources(state: Option<&str>, print: &str) -> Option<[u16; 4]> {
    let mut it = state?.split_whitespace();
    let (day, count, saved) = (it.next()?, it.next()?, it.next()?);
    if saved != print {
        return None;
    }
    parse(&format!("{day}.{count}")).ok()
}

/// The release count for `date`: one more than the last on the same day, else
/// 1. Reads the two-field state the old build script wrote as well.
fn next_count(state: Option<&str>, date: &str) -> u16 {
    let mut it = state.unwrap_or("").split_whitespace();
    match (it.next(), it.next().and_then(|n| n.parse::<u16>().ok())) {
        (Some(d), Some(n)) if d == date => n.saturating_add(1).max(1),
        _ => 1,
    }
}

/// The files and folders a release is built from: the workspace manifest, lock
/// file and toolchain pin, and each crate's manifest, build script, sources and
/// assets. Paths that don't exist are left out.
fn source_roots(workspace: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = ["Cargo.toml", "Cargo.lock", "rust-toolchain.toml"]
        .iter()
        .map(|f| workspace.join(f))
        .collect();
    let mut crates = vec![
        workspace.join("marquee-core"),
        workspace.join("slint-app"),
        workspace.join("build-version"),
    ];
    if let Ok(rd) = std::fs::read_dir(workspace.join("asio")) {
        crates.extend(rd.filter_map(Result::ok).map(|e| e.path()));
    }
    for c in crates.iter().filter(|c| c.join("Cargo.toml").is_file()) {
        for part in ["Cargo.toml", "build.rs", "src", "ui", "assets"] {
            roots.push(c.join(part));
        }
    }
    roots.retain(|p| p.exists());
    roots.sort();
    roots
}

/// What goes into the binaries, as one number: every file under
/// [`source_roots`] by its path relative to the workspace and its content
/// (carriage returns dropped, so a checkout's line endings don't count), and
/// the compiler's version. FNV-1a, 64 bits, in hex.
fn fingerprint(workspace: &Path) -> String {
    fn walk(path: &Path, out: &mut Vec<PathBuf>) {
        if path.is_dir() {
            if let Ok(rd) = std::fs::read_dir(path) {
                for e in rd.filter_map(Result::ok) {
                    walk(&e.path(), out);
                }
            }
        } else {
            out.push(path.to_path_buf());
        }
    }
    let mut files = Vec::new();
    for root in source_roots(workspace) {
        walk(&root, &mut files);
    }
    let mut named: Vec<(String, PathBuf)> = files
        .into_iter()
        .filter_map(|f| {
            let name = f
                .strip_prefix(workspace)
                .ok()?
                .to_string_lossy()
                .replace('\\', "/");
            Some((name, f))
        })
        .collect();
    named.sort();

    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |bytes: &[u8]| {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    for (name, path) in &named {
        eat(name.as_bytes());
        eat(&[0]);
        for &b in std::fs::read(path).unwrap_or_default().iter() {
            if b != b'\r' {
                eat(&[b]);
            }
        }
        eat(&[0]);
    }
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    if let Ok(out) = std::process::Command::new(rustc).arg("-V").output() {
        eat(String::from_utf8_lossy(&out.stdout).trim().as_bytes());
    }
    format!("{h:016x}")
}

/// Today in local time. The UTC date is the wrong day for part of every day
/// away from UTC, and a release is dated by the person who cut it.
#[cfg(windows)]
pub fn local_date() -> (u16, u16, u16) {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(time: *mut SystemTime);
    }
    let mut t = SystemTime::default();
    // SAFETY: `t` is a live, writable SYSTEMTIME (eight WORDs, matching the
    // struct above); GetLocalTime only fills it in and cannot fail.
    unsafe { GetLocalTime(&mut t) };
    (t.year, t.month, t.day)
}

/// Today in local time (`date` follows `TZ` and `/etc/localtime`), else UTC.
#[cfg(not(windows))]
pub fn local_date() -> (u16, u16, u16) {
    let from_date = std::process::Command::new("date")
        .arg("+%Y %m %d")
        .output()
        .ok()
        .and_then(|out| {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let parts: Vec<u16> = text
                .split_whitespace()
                .filter_map(|v| v.parse().ok())
                .collect();
            match parts[..] {
                [y, m, d] => Some((y, m, d)),
                _ => None,
            }
        });
    from_date.unwrap_or_else(|| {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        civil_from_days((secs / 86_400) as i64)
    })
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
#[cfg(any(not(windows), test))]
fn civil_from_days(days: i64) -> (u16, u16, u16) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u16;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u16;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as u16;
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_numbers_parse() {
        assert_eq!(parse("2026.12.3.1"), Ok([2026, 12, 3, 1]));
        assert_eq!(parse("2026.1.31.65535"), Ok([2026, 1, 31, 65535]));
    }

    #[test]
    fn anything_else_is_refused() {
        for bad in [
            "",
            "dev",
            "ci",
            "dev-12",
            "1.2.0",
            "v2026.12.3.1",
            "2026.12.3",
            "2026.12.3.1.1",
            "2026.12.03.1",
            "2026.012.3.1",
            "2026.12.3.01",
            "2026.12.3.0",
            "2026.0.3.1",
            "2026.13.3.1",
            "2026.12.0.1",
            "2026.12.32.1",
            "2026.12.3.65536",
            "26.12.3.1",
            "2026.12.3-dev",
            "2026.12.3.1 ",
            "2026.12.3.+1",
            "2026..3.1",
        ] {
            assert!(
                parse(bad).is_err(),
                "{bad:?} should not be a release number"
            );
        }
    }

    #[test]
    fn a_version_reads_back_as_its_parts() {
        let v = Version::release([2026, 12, 3, 2]);
        assert_eq!(v.text, "2026.12.3.2");
        assert!(v.release);
        assert_eq!(parse(&v.text), Ok(v.parts));
        assert_eq!(v.resource_number(), 0x07EA_000C_0003_0002);

        let dev = Version::dev((2026, 12, 3));
        assert_eq!(dev.text, "2026.12.3-dev");
        assert_eq!(dev.parts, [2026, 12, 3, 0]);
        assert!(!dev.release);
        assert!(
            parse(&dev.text).is_err(),
            "a dev build has no release number"
        );
    }

    #[test]
    fn the_count_goes_up_within_a_day_and_restarts_on_the_next() {
        assert_eq!(next_count(None, "2026.12.3"), 1);
        assert_eq!(next_count(Some(""), "2026.12.3"), 1);
        assert_eq!(next_count(Some("2026.12.3 4 abc"), "2026.12.3"), 5);
        assert_eq!(next_count(Some("2026.12.2 4 abc"), "2026.12.3"), 1);
        // The two-field state the old build script left behind.
        assert_eq!(next_count(Some("2026.12.3 23"), "2026.12.3"), 24);
        assert_eq!(next_count(Some("2026.12.3 65535 abc"), "2026.12.3"), 65535);
        assert_eq!(next_count(Some("2026.12.3 junk"), "2026.12.3"), 1);
    }

    #[test]
    fn the_same_sources_keep_their_number() {
        let state = Some("2026.12.3 4 abc");
        assert_eq!(same_sources(state, "abc"), Some([2026, 12, 3, 4]));
        assert_eq!(same_sources(state, "abd"), None);
        assert_eq!(same_sources(Some("2026.12.3 4"), "abc"), None);
        assert_eq!(same_sources(Some("2026.12.03 4 abc"), "abc"), None);
        assert_eq!(same_sources(None, "abc"), None);
    }

    #[test]
    fn a_release_is_numbered_once_per_set_of_sources() {
        let today = (2026, 12, 3);
        // Nothing recorded: the day's first.
        assert_eq!(release_parts(None, None, "abc", today), [2026, 12, 3, 1]);
        // The old build script's state, which had no fingerprint: carry on
        // from its count.
        let old = Some("2026.12.3 23");
        assert_eq!(release_parts(None, old, "abc", today), [2026, 12, 3, 24]);
        // Whichever app's build script runs second sees the first's record.
        let first = Some("2026.12.3 24 abc");
        assert_eq!(release_parts(None, first, "abc", today), [2026, 12, 3, 24]);
        // The same sources released again on a later day keep their number.
        assert_eq!(
            release_parts(None, first, "abc", (2026, 12, 9)),
            [2026, 12, 3, 24]
        );
        // Changed sources: the next number, or the next day's first.
        assert_eq!(release_parts(None, first, "abd", today), [2026, 12, 3, 25]);
        assert_eq!(
            release_parts(None, first, "abd", (2026, 12, 4)),
            [2026, 12, 4, 1]
        );
        // A number given from outside wins over all of it.
        assert_eq!(
            release_parts(Some([2026, 12, 3, 2]), first, "abd", (2026, 12, 4)),
            [2026, 12, 3, 2]
        );
    }

    #[test]
    fn the_fingerprint_follows_content_and_ignores_line_endings() {
        let root = std::env::temp_dir().join(format!(
            "mq_build_version_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let src = root.join("slint-app").join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(root.join("Cargo.toml"), "[workspace]\n").unwrap();
        std::fs::write(root.join("slint-app").join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(src.join("main.rs"), "fn main() {}\n").unwrap();
        let first = fingerprint(&root);

        // The state files sit beside the sources and must not feed back in.
        std::fs::write(root.join("slint-app").join(".build-version"), "x").unwrap();
        std::fs::write(root.join("slint-app").join(".app-version"), "x").unwrap();
        assert_eq!(fingerprint(&root), first);

        std::fs::write(src.join("main.rs"), "fn main() {}\r\n").unwrap();
        assert_eq!(fingerprint(&root), first, "CRLF checkout, same sources");

        std::fs::write(src.join("main.rs"), "fn main() { }\n").unwrap();
        assert_ne!(fingerprint(&root), first);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn civil_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(20_790), (2026, 12, 3));
    }
}
