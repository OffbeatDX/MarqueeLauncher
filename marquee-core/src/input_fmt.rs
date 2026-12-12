//! Pretty formatting and canonical serialization of keyboard & gamepad bindings.

/// Format a controller input token (`b0`, `a1-`) for button legends.
pub fn pretty_pad(input: &str) -> String {
    if input.is_empty() {
        return "—".to_string();
    }
    if let Some(rest) = input.strip_prefix('b') {
        if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
            return format!("Btn {rest}");
        }
    } else if let Some(rest) = input.strip_prefix('a') {
        if let Some(idx) = rest.strip_suffix('-') {
            if !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()) {
                return format!("Axis {idx}−");
            }
        } else if let Some(idx) = rest.strip_suffix('+') {
            if !idx.is_empty() && idx.bytes().all(|b| b.is_ascii_digit()) {
                return format!("Axis {idx}+");
            }
        }
    }
    input.to_string()
}

/// Format a keyboard binding string (`ArrowLeft`, `Ctrl+Shift+F12`) for legends.
pub fn pretty_kb(combo: &str) -> String {
    if combo.is_empty() {
        return "—".to_string();
    }
    combo
        .split('+')
        .map(|p| match p {
            "ArrowLeft" => "←",
            "ArrowRight" => "→",
            "ArrowUp" => "↑",
            "ArrowDown" => "↓",
            "Escape" => "Esc",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" + ")
}

/// Normalize a GPUI key name (e.g. `"left"`, `"escape"`, `"a"`, `"f4"`) plus
/// modifiers into the launcher's persisted binding format (matching `settings.json`).
pub fn combo_from_keystroke(key: &str, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
    let k = key.trim();
    if k.is_empty() {
        return None;
    }
    let lower = k.to_ascii_lowercase();
    let canonical = match lower.as_str() {
        // Ignore bare modifier key names if delivered alone.
        "shift" | "control" | "ctrl" | "alt" | "meta" | "super" | "platform" | "function"
        | "capslock" => return None,
        "left" | "arrowleft" => "ArrowLeft".to_string(),
        "right" | "arrowright" => "ArrowRight".to_string(),
        "up" | "arrowup" => "ArrowUp".to_string(),
        "down" | "arrowdown" => "ArrowDown".to_string(),
        "enter" | "return" => "Enter".to_string(),
        "escape" | "esc" => "Escape".to_string(),
        "backspace" => "Backspace".to_string(),
        "tab" => "Tab".to_string(),
        "delete" | "del" => "Delete".to_string(),
        "space" | " " => "Space".to_string(),
        "pageup" => "PageUp".to_string(),
        "pagedown" => "PageDown".to_string(),
        "home" => "Home".to_string(),
        "end" => "End".to_string(),
        "insert" => "Insert".to_string(),
        _ => {
            if let Some(num) = lower
                .strip_prefix('f')
                .and_then(|s| s.parse::<u32>().ok())
                .filter(|n| (1..=24).contains(n))
            {
                format!("F{num}")
            } else {
                let mut chars = k.chars();
                let ch = chars.next()?;
                if chars.next().is_some() || ch.is_control() {
                    return None;
                }
                ch.to_uppercase().to_string()
            }
        }
    };

    let mut parts: Vec<String> = Vec::new();
    if ctrl {
        parts.push("Ctrl".to_string());
    }
    if alt {
        parts.push("Alt".to_string());
    }
    if shift {
        parts.push("Shift".to_string());
    }
    parts.push(canonical);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_plain_letter_uppercases() {
        assert_eq!(
            combo_from_keystroke("a", false, false, false).as_deref(),
            Some("A")
        );
        assert_eq!(
            combo_from_keystroke("/", false, false, false).as_deref(),
            Some("/")
        );
    }

    #[test]
    fn combo_modifier_order_is_ctrl_alt_shift() {
        assert_eq!(
            combo_from_keystroke("z", true, true, true).as_deref(),
            Some("Ctrl+Alt+Shift+Z")
        );
        assert_eq!(
            combo_from_keystroke("z", true, false, false).as_deref(),
            Some("Shift+Z")
        );
    }

    #[test]
    fn combo_special_keys() {
        assert_eq!(
            combo_from_keystroke("left", false, false, false).as_deref(),
            Some("ArrowLeft")
        );
        assert_eq!(
            combo_from_keystroke("escape", false, false, false).as_deref(),
            Some("Escape")
        );
        assert_eq!(
            combo_from_keystroke("enter", false, false, false).as_deref(),
            Some("Enter")
        );
        assert_eq!(
            combo_from_keystroke("space", false, false, false).as_deref(),
            Some("Space")
        );
        assert_eq!(
            combo_from_keystroke("f1", false, false, false).as_deref(),
            Some("F1")
        );
        assert_eq!(
            combo_from_keystroke("f12", false, false, false).as_deref(),
            Some("F12")
        );
    }

    #[test]
    fn combo_lone_modifier_or_empty_is_none() {
        assert_eq!(combo_from_keystroke("shift", true, false, false), None);
        assert_eq!(combo_from_keystroke("", false, false, false), None);
    }

    #[test]
    fn pretty_pad_formats_valid_and_survives_malformed_tokens() {
        assert_eq!(pretty_pad(""), "—");
        assert_eq!(pretty_pad("b0"), "Btn 0");
        assert_eq!(pretty_pad("b12"), "Btn 12");
        assert_eq!(pretty_pad("a0+"), "Axis 0+");
        assert_eq!(pretty_pad("a12-"), "Axis 12−");
        // Malformed / hand-edited tokens must not panic or corrupt output.
        assert_eq!(pretty_pad("a"), "a");
        assert_eq!(pretty_pad("a+"), "a+");
        assert_eq!(pretty_pad("a-"), "a-");
        assert_eq!(pretty_pad("a0"), "a0");
        assert_eq!(pretty_pad("a0−"), "a0−");
        assert_eq!(pretty_pad("b"), "b");
        assert_eq!(pretty_pad("bfoo"), "bfoo");
        assert_eq!(pretty_pad("hat0"), "hat0");
    }
}
