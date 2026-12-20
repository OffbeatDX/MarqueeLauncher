use std::path::PathBuf;

pub const LAUNCHER_VALUE: &str = "MarqueeLauncher";

fn entry() -> Result<PathBuf, String> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .map(|d| d.join("autostart/MarqueeLauncher.desktop"))
        .ok_or_else(|| "No user configuration directory".into())
}

pub fn is_enabled(_: &str) -> bool {
    entry().is_ok_and(|p| p.is_file())
}

pub fn set_enabled(_: &str, enable: bool) -> Result<(), String> {
    let path = entry()?;
    if !enable {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        };
    }
    let exe = crate::config::launcher_exe().map_err(|e| e.to_string())?;
    let exe = exe
        .to_str()
        .filter(|s| !s.contains(['\n', '\r']))
        .ok_or("Unsupported executable path")?;
    let quoted = exe
        .replace('%', "%%")
        .replace('\\', r"\\\\")
        .replace('"', r#"\\""#)
        .replace('$', r"\\$")
        .replace('`', r"\\`");
    let data =
        format!("[Desktop Entry]\nType=Application\nName=Marquee Launcher\nExec=\"{quoted}\"\n");
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(path, data).map_err(|e| e.to_string())
}
