use std::path::Path;

pub const INI_NAME: &str = "segatools.ini";

pub fn has_ini(dir: &Path) -> bool {
    dir.join(INI_NAME).is_file()
}

pub fn host_of(url: &str) -> String {
    let s = url.trim();
    if url.chars().any(char::is_control) || s.chars().any(char::is_whitespace) {
        return String::new();
    }
    let s = s.split_once("://").map(|(_, rest)| rest).unwrap_or(s);
    let authority = s.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, rest)| rest)
        .unwrap_or(authority);
    let (host, suffix) = if let Some(rest) = hostport.strip_prefix('[') {
        let Some((host, suffix)) = rest.split_once(']') else {
            return String::new();
        };
        if host.parse::<std::net::Ipv6Addr>().is_err() {
            return String::new();
        }
        (host, suffix)
    } else {
        let end = hostport.find(':').unwrap_or(hostport.len());
        let (host, suffix) = hostport.split_at(end);
        if host.trim_matches('.').is_empty()
            || host
                .chars()
                .any(|c| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '.'))
        {
            return String::new();
        }
        (host, suffix)
    };
    if !suffix.is_empty()
        && !suffix
            .strip_prefix(':')
            .is_some_and(|s| s.parse::<u16>().is_ok_and(|p| p > 0))
    {
        return String::new();
    }
    host.to_string()
}

fn set_kv(lines: &mut Vec<String>, section: &str, key: &str, value: &str) -> bool {
    let header_tag = format!("[{section}]");
    let header = lines
        .iter()
        .position(|l| l.trim().eq_ignore_ascii_case(&header_tag));
    match header {
        Some(h) => {
            let end = lines[h + 1..]
                .iter()
                .position(|l| l.trim_start().starts_with('['))
                .map(|off| h + 1 + off)
                .unwrap_or(lines.len());
            for line in &mut lines[h + 1..end] {
                let t = line.trim_start();
                if let Some(rest) = strip_key(t, key) {
                    if let Some(existing) = rest.trim_start().strip_prefix('=') {
                        if existing.trim() == value {
                            return false;
                        }
                        *line = format!("{key}={value}");
                        return true;
                    }
                }
            }
            lines.insert(h + 1, format!("{key}={value}"));
            true
        }
        None => {
            if lines.last().map(|l| !l.is_empty()).unwrap_or(false) {
                lines.push(String::new());
            }
            lines.push(header_tag);
            lines.push(format!("{key}={value}"));
            lines.push(String::new());
            true
        }
    }
}

fn strip_key<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let prefix = line.get(..key.len())?;
    if !prefix.eq_ignore_ascii_case(key) {
        return None;
    }
    let rest = &line[key.len()..];
    match rest.chars().next() {
        None => Some(rest),
        Some(c) if c == '=' || c.is_whitespace() => Some(rest),
        _ => None,
    }
}

#[cfg(test)]
pub fn patch_dns(text: &str, host: &str) -> Option<String> {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();
    set_kv(&mut lines, "dns", "default", host).then(|| lines.join(nl))
}

pub(crate) fn validate_server(url: &str, keychip: &str) -> Result<String, String> {
    let host = host_of(url);
    if host.is_empty() {
        return Err("Check the segatools server address in Settings.".into());
    }
    if keychip.chars().any(char::is_control) {
        return Err("The selected server's keychip contains invalid characters.".into());
    }
    Ok(host)
}

pub fn apply_server(folder: &Path, url: &str, keychip: &str) -> Result<(), String> {
    let host = validate_server(url, keychip)?;
    let ini = folder.join(INI_NAME);
    let text =
        std::fs::read_to_string(&ini).map_err(|e| format!("Can't read {}: {e}", ini.display()))?;
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_string())
        .collect();

    let mut changed = set_kv(&mut lines, "dns", "default", &host);
    let keychip = keychip.trim();
    if !keychip.is_empty() {
        changed |= set_kv(&mut lines, "keychip", "id", keychip);
    }
    if !changed {
        return Ok(());
    }

    let mut bak = ini.clone().into_os_string();
    bak.push(".bak");
    std::fs::copy(&ini, std::path::PathBuf::from(bak))
        .map_err(|e| format!("Can't back up {}: {e}", ini.display()))?;
    marquee_asio_shared::atomic_write(&ini, lines.join(nl).as_bytes())
        .map_err(|e| format!("Can't write {}: {e}", ini.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_of_strips_scheme_port_path() {
        assert_eq!(host_of("http://net.example.com:8083/"), "net.example.com");
        assert_eq!(host_of("https://user:pw@aime.host/path?q=1"), "aime.host");
        assert_eq!(host_of("192.168.1.10"), "192.168.1.10");
        assert_eq!(host_of("  aime.local  "), "aime.local");
        assert_eq!(host_of(""), "");
    }

    #[test]
    fn invalid_server_fields_are_rejected_before_io() {
        for address in [
            "http://:80",
            "[::1]junk",
            "host:invalid",
            "host:99999",
            "bad;host",
            "host\r\n",
        ] {
            assert!(validate_server(address, "").is_err(), "{address}");
        }
        assert!(validate_server("aime.local", "KEY\n").is_err());
    }

    #[test]
    fn patch_replaces_existing_default() {
        let ini = "[vfs]\namfs=..\\amfs\n\n[dns]\n; comment stays\ndefault=old.host\n\n[aime]\nenable=1\n";
        let out = patch_dns(ini, "new.host").unwrap();
        assert_eq!(
            out,
            "[vfs]\namfs=..\\amfs\n\n[dns]\n; comment stays\ndefault=new.host\n\n[aime]\nenable=1\n"
        );
    }

    #[test]
    fn patch_is_noop_when_already_set() {
        let ini = "[dns]\ndefault=same.host\n";
        assert!(patch_dns(ini, "same.host").is_none());
    }

    #[test]
    fn patch_inserts_key_when_section_lacks_it() {
        let ini = "[dns]\n; nothing here\n\n[keychip]\nid=X\n";
        let out = patch_dns(ini, "h.ost").unwrap();
        assert_eq!(
            out,
            "[dns]\ndefault=h.ost\n; nothing here\n\n[keychip]\nid=X\n"
        );
    }

    #[test]
    fn patch_appends_section_when_missing() {
        let ini = "[keychip]\nid=X";
        let out = patch_dns(ini, "h.ost").unwrap();
        assert_eq!(out, "[keychip]\nid=X\n\n[dns]\ndefault=h.ost\n");
    }

    #[test]
    fn patch_preserves_crlf() {
        let ini = "[dns]\r\ndefault=old\r\n[aime]\r\n";
        let out = patch_dns(ini, "new").unwrap();
        assert_eq!(out, "[dns]\r\ndefault=new\r\n[aime]\r\n");
    }

    #[test]
    fn patch_ignores_commented_default_and_other_sections() {
        let ini = "[net]\ndefault=keep.me\n[dns]\n;default=commented\n";
        let out = patch_dns(ini, "h.ost").unwrap();
        assert_eq!(
            out,
            "[net]\ndefault=keep.me\n[dns]\ndefault=h.ost\n;default=commented\n"
        );
    }

    #[test]
    fn patch_handles_spaces_around_equals() {
        let ini = "[dns]\ndefault = old.host\n";
        let out = patch_dns(ini, "new.host").unwrap();
        assert_eq!(out, "[dns]\ndefault=new.host\n");
    }

    #[test]
    fn strip_key_matches_whole_token_only() {
        assert!(strip_key("default=x", "default").is_some());
        assert!(strip_key("default = x", "default").is_some());
        assert!(strip_key("DEFAULT=x", "default").is_some());
        assert!(strip_key("defaulting=x", "default").is_none());
        assert!(strip_key("id=ABC", "id").is_some());
        // Multi-byte UTF-8 straddling key.len() must not panic.
        assert!(strip_key(";あ=1", "id").is_none());
        assert!(strip_key("; don’t edit", "default").is_none());
        assert!(strip_key("あ", "id").is_none());
    }

    #[test]
    fn set_kv_handles_non_ascii_comments_in_section() {
        let ini = "[dns]\n; don’t change this\ndefault=old.host\n\n[keychip]\n;あ\nid=OLD\n";
        let mut lines: Vec<String> = ini.split('\n').map(str::to_string).collect();
        assert!(set_kv(&mut lines, "dns", "default", "new.host"));
        assert!(set_kv(&mut lines, "keychip", "id", "NEW"));
        let out = lines.join("\n");
        assert!(out.contains("default=new.host"));
        assert!(out.contains("id=NEW"));
    }

    #[test]
    fn set_kv_patches_dns_and_keychip_together() {
        let ini = "[dns]\ndefault=old.host\n\n[keychip]\nid=OLD0000\n";
        let nl = "\n";
        let mut lines: Vec<String> = ini.split('\n').map(str::to_string).collect();
        assert!(set_kv(&mut lines, "dns", "default", "new.host"));
        assert!(set_kv(&mut lines, "keychip", "id", "A69E-01A12345678"));
        let out = lines.join(nl);
        assert!(out.contains("default=new.host"));
        assert!(out.contains("id=A69E-01A12345678"));
    }

    #[test]
    fn set_kv_inserts_keychip_id_when_section_present_but_key_absent() {
        let mut lines: Vec<String> = "[keychip]\nenable=1\n"
            .split('\n')
            .map(str::to_string)
            .collect();
        assert!(set_kv(&mut lines, "keychip", "id", "KC123"));
        assert_eq!(lines.join("\n"), "[keychip]\nid=KC123\nenable=1\n");
    }

    #[test]
    fn set_kv_appends_keychip_section_when_missing() {
        let mut lines: Vec<String> = "[dns]\ndefault=h\n"
            .split('\n')
            .map(str::to_string)
            .collect();
        assert!(set_kv(&mut lines, "keychip", "id", "KC123"));
        assert_eq!(
            lines.join("\n"),
            "[dns]\ndefault=h\n\n[keychip]\nid=KC123\n"
        );
    }

    #[test]
    fn set_kv_noop_when_value_matches() {
        let mut lines: Vec<String> = "[keychip]\nid=KC123\n"
            .split('\n')
            .map(str::to_string)
            .collect();
        assert!(!set_kv(&mut lines, "keychip", "id", "KC123"));
    }

    #[test]
    fn host_of_handles_path_at_ipv6_and_rejects_control_chars() {
        assert_eq!(
            host_of("https://legit.example/path/@evil.example"),
            "legit.example"
        );
        assert_eq!(host_of("http://[::1]:8080/a"), "::1");
        assert_eq!(host_of("http://host\n[vfs]\namfs=evil"), "");
    }

    #[test]
    fn apply_server_rejects_newline_injection() {
        let dir = std::env::temp_dir().join(format!("mq_sega_inj_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(INI_NAME), "[dns]\ndefault=old\n").unwrap();
        assert!(apply_server(&dir, "http://host\n[vfs]\namfs=evil", "KEY").is_err());
        assert!(apply_server(&dir, "http://good.host", "KEY\r\n[vfs]\namfs=evil").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
