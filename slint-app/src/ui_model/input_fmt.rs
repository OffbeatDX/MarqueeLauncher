use crate::config::{self, Config};
use crate::{gamepad, AppWindow, BindRow, Controls, PadProfile};
use slint::ComponentHandle;
use slint::{ModelRc, VecModel};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

pub(crate) fn set_force_stop_display(app: &AppWindow, combo: &str) {
    app.global::<Controls>()
        .set_force_stop_hotkey(if combo.trim().is_empty() {
            "Disabled".into()
        } else {
            pretty_kb(combo).into()
        });
}

fn bind_rows(
    group: &str,
    mut pretty_bound: impl FnMut(&str) -> (String, bool),
) -> ModelRc<BindRow> {
    let rows: Vec<BindRow> = config::ACTIONS
        .iter()
        .filter(|a| a.category == group)
        .map(|a| {
            let (pretty, bound) = pretty_bound(a.id);
            BindRow {
                action: a.id.into(),
                label: a.label.into(),
                pretty: pretty.into(),
                bound,
            }
        })
        .collect();
    ModelRc::from(Rc::new(VecModel::from(rows)))
}

pub(crate) fn refresh_kb_models(app: &AppWindow, cfg: &Config) {
    refresh_kb_models_only(app, cfg);
    super::refresh_hints(app, cfg);
}

pub(crate) fn refresh_kb_models_only(app: &AppWindow, cfg: &Config) {
    let build = |group: &str| {
        bind_rows(group, |id| {
            let combo = config::kb_binding_ref(cfg, id);
            (pretty_kb(combo), !combo.is_empty())
        })
    };
    app.global::<Controls>().set_kb_nav(build("Navigation"));
    app.global::<Controls>().set_kb_game(build("Game"));
    app.global::<Controls>().set_kb_app(build("App"));
}

pub(crate) fn rebuild_pad_profiles(
    app: &AppWindow,
    cfg: &Config,
    gp_shared: &Arc<Mutex<gamepad::Shared>>,
) {
    refresh_pad_models(app, cfg);
    let mut s = gp_shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    s.profiles = gamepad::parse_profiles(&cfg.settings.bindings.controllers);
    s.reprime = true;
}

pub(crate) fn refresh_pad_models(app: &AppWindow, cfg: &Config) {
    refresh_pad_models_only(app, cfg);
    super::refresh_hints(app, cfg);
}

pub(crate) fn refresh_pad_models_only(app: &AppWindow, cfg: &Config) {
    let profiles: Vec<PadProfile> = config::pad_list(cfg)
        .iter()
        .map(|p| {
            let rows = |group: &str| {
                bind_rows(group, |id| {
                    let input = config::pad_binding(cfg, &p.id, id);
                    (pretty_pad(&input), !input.is_empty())
                })
            };
            PadProfile {
                id: p.id.as_str().into(),
                name: p.name.as_str().into(),
                relative_axis: p.relative,
                nav: rows("Navigation"),
                game: rows("Game"),
                app: rows("App"),
            }
        })
        .collect();
    app.global::<Controls>()
        .set_pad_profiles(ModelRc::from(Rc::new(VecModel::from(profiles))));
}

pub(crate) use marquee_core::input_fmt::{pretty_kb, pretty_pad};

pub(crate) fn combo_from_event(text: &str, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
    let c = text.chars().next()?;
    let name = match c {
        '\u{F702}' => "ArrowLeft".to_string(),
        '\u{F703}' => "ArrowRight".to_string(),
        '\u{F700}' => "ArrowUp".to_string(),
        '\u{F701}' => "ArrowDown".to_string(),
        '\u{000a}' | '\u{000d}' => "Enter".to_string(),
        '\u{001b}' => "Escape".to_string(),
        '\u{0008}' => "Backspace".to_string(),
        '\u{0009}' => "Tab".to_string(),
        '\u{007f}' => "Delete".to_string(),
        '\u{0020}' => "Space".to_string(),
        '\u{F72C}' => "PageUp".to_string(),
        '\u{F72D}' => "PageDown".to_string(),
        '\u{F729}' => "Home".to_string(),
        '\u{F72B}' => "End".to_string(),
        '\u{F727}' => "Insert".to_string(),
        '\u{F704}'..='\u{F71B}' => format!("F{}", (c as u32 - 0xF704) + 1),
        '\u{0010}'..='\u{001f}' => return None,
        other if other.is_control() => return None,
        other => other.to_uppercase().to_string(),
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
    parts.push(name);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn combo_plain_letter_uppercases() {
        assert_eq!(
            combo_from_event("a", false, false, false).as_deref(),
            Some("A")
        );
        assert_eq!(
            combo_from_event("/", false, false, false).as_deref(),
            Some("/")
        );
    }

    #[test]
    fn combo_modifier_order_is_ctrl_alt_shift() {
        assert_eq!(
            combo_from_event("z", true, true, true).as_deref(),
            Some("Ctrl+Alt+Shift+Z")
        );
        assert_eq!(
            combo_from_event("z", true, false, false).as_deref(),
            Some("Shift+Z")
        );
    }

    #[test]
    fn combo_special_keys() {
        assert_eq!(
            combo_from_event("\u{F702}", false, false, false).as_deref(),
            Some("ArrowLeft")
        );
        assert_eq!(
            combo_from_event("\u{001b}", false, false, false).as_deref(),
            Some("Escape")
        );
        assert_eq!(
            combo_from_event("\u{000a}", false, false, false).as_deref(),
            Some("Enter")
        );
        assert_eq!(
            combo_from_event("\u{0020}", false, false, false).as_deref(),
            Some("Space")
        );
        assert_eq!(
            combo_from_event("\u{F704}", false, false, false).as_deref(),
            Some("F1")
        );
        assert_eq!(
            combo_from_event("\u{F707}", false, false, false).as_deref(),
            Some("F4")
        );
    }

    #[test]
    fn combo_lone_modifier_or_empty_is_none() {
        assert_eq!(combo_from_event("\u{0010}", true, false, false), None);
        assert_eq!(combo_from_event("", false, false, false), None);
    }
}
