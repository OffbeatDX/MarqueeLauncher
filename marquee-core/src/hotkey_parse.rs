//! Parsing for global force-stop hotkey strings (`Ctrl+Shift+F12`, etc.).

#[cfg(windows)]
pub fn is_supported(combo: &str) -> bool {
    parse_hotkey(combo).is_some()
}

#[cfg(not(windows))]
pub fn is_supported(combo: &str) -> bool {
    !combo.trim().is_empty()
}

#[cfg(windows)]
pub fn parse_hotkey(combo: &str) -> Option<(u32, u32)> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN,
    };
    if combo.trim().is_empty() {
        return None;
    }
    let mut mods: u32 = 0;
    let mut vk: Option<u32> = None;
    for part in combo.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "alt" => mods |= MOD_ALT,
            "win" | "super" | "meta" => mods |= MOD_WIN,
            _ => {
                if vk.is_some() {
                    return None;
                }
                vk = vk_from(part);
                vk?;
            }
        }
    }
    let vk = vk?;
    // RegisterHotKey swallows the key system-wide, so a bare letter or digit
    // would stop reaching the game (and every other app). F-keys can stand alone.
    if mods == 0 && !(0x70..=0x87).contains(&vk) {
        return None;
    }
    Some((mods | MOD_NOREPEAT, vk))
}

#[cfg(windows)]
fn vk_from(key: &str) -> Option<u32> {
    let k = key.to_ascii_uppercase();
    if let Some(n) = k.strip_prefix('F') {
        if let Ok(num) = n.parse::<u32>() {
            if (1..=24).contains(&num) {
                return Some(0x70 + (num - 1));
            }
        }
    }
    if k.len() == 1 {
        let c = k.as_bytes()[0];
        if c.is_ascii_uppercase() || c.is_ascii_digit() {
            return Some(c as u32);
        }
    }
    None
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT};

    #[test]
    fn parses_modifiers_and_fkey() {
        let (m, vk) = parse_hotkey("Ctrl+Shift+F12").unwrap();
        assert_eq!(m, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT);
        assert_eq!(vk, 0x7B);
    }

    #[test]
    fn parses_letter() {
        let (_, vk) = parse_hotkey("Alt+Q").unwrap();
        assert_eq!(vk, 'Q' as u32);
    }

    #[test]
    fn rejects_empty_or_modifier_only_or_garbage() {
        assert!(parse_hotkey("").is_none());
        assert!(parse_hotkey("Ctrl+Shift").is_none());
        assert!(parse_hotkey("Ctrl+Nope").is_none());
        assert!(parse_hotkey("A+B").is_none());
    }

    #[test]
    fn bare_letter_rejected_but_bare_fkey_allowed() {
        assert!(parse_hotkey("Q").is_none());
        assert!(parse_hotkey("7").is_none());
        assert_eq!(parse_hotkey("F9").map(|(_, vk)| vk), Some(0x78));
    }
}
