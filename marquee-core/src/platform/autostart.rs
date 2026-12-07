//! "Start with Windows" / "Start at login".
//!
//! Windows keeps its Run-key entry in `marquee_asio_admin::autostart`, shared
//! with the tray app. Linux follows the XDG Autostart spec: a desktop entry in
//! `$XDG_CONFIG_HOME/autostart` (else `~/.config/autostart`), which every
//! freedesktop session (GNOME, KDE, XFCE, Cinnamon, …) starts at login.
//! Other platforms report it off and refuse to turn it on.

/// The launcher's own entry. On Windows it is the Run-key value name; on Linux
/// it names `marquee-launcher.desktop`.
pub const LAUNCHER_VALUE: &str = "MarqueeLauncher";

#[cfg(windows)]
pub fn is_enabled(name: &str) -> bool {
    marquee_asio_admin::autostart::is_enabled(name)
}

#[cfg(windows)]
pub fn set_enabled(name: &str, enable: bool) -> Result<(), String> {
    marquee_asio_admin::autostart::set_enabled(name, enable)
}

#[cfg(target_os = "linux")]
pub fn is_enabled(name: &str) -> bool {
    xdg::autostart_dir().is_some_and(|d| xdg::is_enabled_in(&d, name))
}

#[cfg(target_os = "linux")]
pub fn set_enabled(name: &str, enable: bool) -> Result<(), String> {
    let dir = xdg::autostart_dir()
        .ok_or_else(|| "Neither XDG_CONFIG_HOME nor HOME is set".to_string())?;
    let exe = std::env::current_exe().map_err(|e| format!("Couldn't find the launcher: {e}"))?;
    xdg::set_enabled_in(&dir, name, enable, &exe)
}

#[cfg(all(not(windows), not(target_os = "linux")))]
pub fn is_enabled(_name: &str) -> bool {
    false
}

#[cfg(all(not(windows), not(target_os = "linux")))]
pub fn set_enabled(_name: &str, _enable: bool) -> Result<(), String> {
    Err("Autostart is not supported on this platform yet".into())
}

/// The XDG desktop-entry side, pure over a directory so it is tested on every
/// platform.
#[cfg(any(target_os = "linux", test))]
mod xdg {
    use std::path::Path;

    /// `$XDG_CONFIG_HOME/autostart`, else `$HOME/.config/autostart`. A
    /// relative `XDG_CONFIG_HOME` is invalid per the spec and ignored.
    #[cfg(target_os = "linux")]
    pub(super) fn autostart_dir() -> Option<std::path::PathBuf> {
        crate::config::xdg_dir(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
            ".config",
        )
        .map(|d| d.join("autostart"))
    }

    /// The entry's file name for an autostart value name.
    pub(super) fn file_name(name: &str) -> String {
        if name == super::LAUNCHER_VALUE {
            "marquee-launcher.desktop".into()
        } else {
            let stem: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            format!("{stem}.desktop")
        }
    }

    /// One argument of an `Exec=` line, quoted per the Desktop Entry spec:
    /// quoted when it holds a reserved character, with `"`, `` ` ``, `$` and
    /// `\` escaped inside the quotes, `%` doubled (it introduces field
    /// codes), and then the string-value escapes on top (the spec applies
    /// those first when reading, so a quoted backslash ends up as `\\\\`).
    pub(super) fn exec_arg(arg: &str) -> String {
        const RESERVED: &[char] = &[
            ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#',
            '(', ')', '`',
        ];
        let arg = arg.replace('%', "%%");
        let quoted = if arg.is_empty() || arg.contains(RESERVED) {
            let mut q = String::with_capacity(arg.len() + 2);
            q.push('"');
            for c in arg.chars() {
                if matches!(c, '"' | '`' | '$' | '\\') {
                    q.push('\\');
                }
                q.push(c);
            }
            q.push('"');
            q
        } else {
            arg
        };
        escape_string(&quoted)
    }

    /// The general escapes for a `string` value.
    fn escape_string(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\t' => out.push_str("\\t"),
                '\r' => out.push_str("\\r"),
                c => out.push(c),
            }
        }
        out
    }

    /// The desktop entry that starts `exe` at login.
    pub(super) fn desktop_entry(exe: &Path) -> String {
        format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Version=1.0\n\
             Name=Marquee Launcher\n\
             Comment=Controller-driven game launcher\n\
             Exec={}\n\
             Terminal=false\n\
             X-GNOME-Autostart-enabled=true\n",
            exec_arg(&exe.to_string_lossy())
        )
    }

    /// The entry exists and isn't switched off by `Hidden=true` or
    /// `X-GNOME-Autostart-enabled=false` (a desktop's own settings app may
    /// have done either instead of deleting it).
    pub(super) fn is_enabled_in(dir: &Path, name: &str) -> bool {
        let Ok(text) = std::fs::read_to_string(dir.join(file_name(name))) else {
            return false;
        };
        !text.lines().map(str::trim).any(|l| {
            l.eq_ignore_ascii_case("Hidden=true")
                || l.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
        })
    }

    pub(super) fn set_enabled_in(
        dir: &Path,
        name: &str,
        enable: bool,
        exe: &Path,
    ) -> Result<(), String> {
        let path = dir.join(file_name(name));
        if !enable {
            return match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(format!("Couldn't remove {}: {e}", path.display())),
            };
        }
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("Couldn't create {}: {e}", dir.display()))?;
        let tmp = path.with_extension("desktop.part");
        std::fs::write(&tmp, desktop_entry(exe))
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&tmp);
                format!("Couldn't write {}: {e}", path.display())
            })
    }
}

#[cfg(test)]
mod tests {
    use super::xdg::*;
    use super::LAUNCHER_VALUE;
    use std::path::Path;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "mq_autostart_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn plain_paths_go_unquoted() {
        assert_eq!(
            exec_arg("/opt/marquee/marquee-slint"),
            "/opt/marquee/marquee-slint"
        );
    }

    #[test]
    fn reserved_characters_are_quoted_and_escaped() {
        assert_eq!(
            exec_arg("/home/a b/Marquee Launcher"),
            "\"/home/a b/Marquee Launcher\""
        );
        // `"` and `$` get a backslash inside the quotes; that backslash is
        // then itself escaped as a string value.
        assert_eq!(exec_arg("/x/\"q\"$"), "\"/x/\\\\\"q\\\\\"\\\\$\"");
        // A literal backslash: quoting doubles it, the string escape doubles both.
        assert_eq!(exec_arg("/x\\y"), "\"/x\\\\\\\\y\"");
        // Field codes.
        assert_eq!(exec_arg("/x/100%"), "/x/100%%");
    }

    #[test]
    fn entry_is_a_valid_autostart_desktop_file() {
        let text = desktop_entry(Path::new("/home/me/Games/Marquee Launcher/marquee"));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "[Desktop Entry]");
        assert!(lines.contains(&"Type=Application"));
        assert!(lines.contains(&"Version=1.0"));
        assert!(lines.contains(&"Name=Marquee Launcher"));
        assert!(lines.contains(&"Exec=\"/home/me/Games/Marquee Launcher/marquee\""));
        assert!(lines.contains(&"X-GNOME-Autostart-enabled=true"));
    }

    #[test]
    fn launcher_entry_file_name() {
        assert_eq!(file_name(LAUNCHER_VALUE), "marquee-launcher.desktop");
        assert_eq!(file_name("Other App"), "other-app.desktop");
    }

    #[test]
    fn enable_disable_round_trip() {
        let dir = temp_dir("rt");
        let exe = Path::new("/usr/bin/marquee");
        assert!(!is_enabled_in(&dir, LAUNCHER_VALUE));
        set_enabled_in(&dir, LAUNCHER_VALUE, true, exe).unwrap();
        assert!(is_enabled_in(&dir, LAUNCHER_VALUE));
        let text = std::fs::read_to_string(dir.join("marquee-launcher.desktop")).unwrap();
        assert!(text.contains("Exec=/usr/bin/marquee\n"));
        // Turning it on again rewrites in place.
        set_enabled_in(&dir, LAUNCHER_VALUE, true, exe).unwrap();
        set_enabled_in(&dir, LAUNCHER_VALUE, false, exe).unwrap();
        assert!(!is_enabled_in(&dir, LAUNCHER_VALUE));
        // Removing what isn't there is fine.
        set_enabled_in(&dir, LAUNCHER_VALUE, false, exe).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn entry_switched_off_by_the_desktop_counts_as_off() {
        let dir = temp_dir("hidden");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("marquee-launcher.desktop"),
            "[Desktop Entry]\nType=Application\nExec=x\nHidden=true\n",
        )
        .unwrap();
        assert!(!is_enabled_in(&dir, LAUNCHER_VALUE));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
