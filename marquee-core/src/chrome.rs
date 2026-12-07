//! The UI font. Windows keeps Segoe UI (`Theme.font-ui`'s default); on Linux
//! it is the desktop's own (KDE's or GNOME's setting), so the launcher doesn't
//! ask fontconfig for a font it is unlikely to have.

#[cfg(not(windows))]
use std::sync::OnceLock;

/// The UI font family on Windows: Segoe UI.
#[cfg(windows)]
pub fn ui_font() -> &'static str {
    "Segoe UI"
}

/// The desktop's UI font family, read once: KDE's `kdeglobals`, else GNOME's
/// `font-name` (in the order the running desktop suggests). Empty when
/// neither says, which leaves the choice to fontconfig's default sans.
#[cfg(not(windows))]
pub fn ui_font() -> &'static str {
    static FONT: OnceLock<String> = OnceLock::new();
    FONT.get_or_init(desktop_font).as_str()
}

#[cfg(target_os = "linux")]
fn desktop_font() -> String {
    let kde = || {
        let dir = crate::config::xdg_dir(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
            ".config",
        )?;
        parse_kdeglobals_font(&std::fs::read_to_string(dir.join("kdeglobals")).ok()?)
    };
    let gnome = || {
        let out = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "font-name"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        parse_gsettings_font(&String::from_utf8_lossy(&out.stdout))
    };
    let on_kde = std::env::var("XDG_CURRENT_DESKTOP")
        .map(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("KDE")))
        .unwrap_or(false);
    let font = if on_kde {
        kde().or_else(gnome)
    } else {
        gnome().or_else(kde)
    };
    font.unwrap_or_default()
}

#[cfg(all(not(windows), not(target_os = "linux")))]
fn desktop_font() -> String {
    String::new()
}

/// The family from `[General] font=` in `kdeglobals`: a Qt font string,
/// `Family,pointSize,pixelSize,…`.
#[cfg(any(target_os = "linux", test))]
fn parse_kdeglobals_font(text: &str) -> Option<String> {
    let mut in_general = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_general = line == "[General]";
            continue;
        }
        if !in_general {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.trim() == "font" {
            let family = value.split(',').next().unwrap_or_default().trim();
            return (!family.is_empty()).then(|| family.to_owned());
        }
    }
    None
}

/// The family from `gsettings get … font-name`: a quoted Pango description,
/// `'Cantarell 11'`, whose trailing size (and style words before it) go.
#[cfg(any(target_os = "linux", test))]
fn parse_gsettings_font(out: &str) -> Option<String> {
    const STYLES: &[&str] = &[
        "Regular",
        "Bold",
        "Italic",
        "Oblique",
        "Light",
        "Medium",
        "Semi-Bold",
        "SemiBold",
        "Thin",
        "Book",
    ];
    let desc = out.trim().trim_matches(|c| c == '\'' || c == '"').trim();
    let mut words: Vec<&str> = desc.split_whitespace().collect();
    if words.last().is_some_and(|w| w.parse::<f32>().is_ok()) {
        words.pop();
    }
    while words.len() > 1 && words.last().is_some_and(|w| STYLES.contains(w)) {
        words.pop();
    }
    let family = words.join(" ");
    let family = family.trim_end_matches(',').trim();
    (!family.is_empty()).then(|| family.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kdeglobals_font_is_the_general_family() {
        let text = "[Colors:View]\nfont=Wrong,1\n\n[General]\nColorScheme=BreezeDark\nfont=Noto Sans,10,-1,5,50,0,0,0,0,0\n[WM]\nfont=Other,9\n";
        assert_eq!(parse_kdeglobals_font(text).as_deref(), Some("Noto Sans"));
        assert_eq!(parse_kdeglobals_font("[General]\nfont=\n"), None);
        assert_eq!(parse_kdeglobals_font("[WM]\nfont=Inter,10\n"), None);
    }

    #[test]
    fn gsettings_font_drops_quotes_size_and_style() {
        assert_eq!(
            parse_gsettings_font("'Cantarell 11'\n").as_deref(),
            Some("Cantarell")
        );
        assert_eq!(
            parse_gsettings_font("'Noto Sans Bold 10.5'").as_deref(),
            Some("Noto Sans")
        );
        assert_eq!(
            parse_gsettings_font("'Adwaita Sans 11'").as_deref(),
            Some("Adwaita Sans")
        );
        assert_eq!(parse_gsettings_font("''"), None);
        assert_eq!(parse_gsettings_font("'12'"), None);
    }
}
