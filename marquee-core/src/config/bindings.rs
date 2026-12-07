use std::collections::BTreeMap;

use super::schema::{default_kb, ControllerProfile, ACTIONS};
use super::Config;

/// Zero-allocation slice view of the key combo bound to `action`. An action never set falls back
/// to its default, unless another action was explicitly given that combo: a default added in a later
/// version mustn't steal a key someone already bound.
pub fn kb_binding_ref<'a>(cfg: &'a Config, action: &str) -> &'a str {
    let kb = &cfg.settings.bindings.keyboard;
    if let Some(c) = kb.get(action) {
        return c.as_str();
    }
    let d = default_kb(action);
    if d.is_empty() || kb.iter().any(|(k, v)| k != action && v == d) {
        return "";
    }
    d
}

/// The key combo bound to `action`.
pub fn kb_binding(cfg: &Config, action: &str) -> String {
    kb_binding_ref(cfg, action).to_string()
}

/// Both up and down are bound on the keyboard (see `gamepad::Origin`).
pub fn kb_vertical(cfg: &Config) -> bool {
    !kb_binding_ref(cfg, "nav-up").is_empty() && !kb_binding_ref(cfg, "nav-down").is_empty()
}

pub fn kb_lookup(cfg: &Config, combo: &str) -> Option<&'static str> {
    if combo.is_empty() {
        return None;
    }
    ACTIONS
        .iter()
        .map(|a| a.id)
        .find(|id| kb_binding_ref(cfg, id) == combo)
}

pub fn set_kb_binding(cfg: &mut Config, action: &str, combo: &str) {
    if !combo.is_empty() {
        let conflicts: Vec<&'static str> = ACTIONS
            .iter()
            .map(|a| a.id)
            .filter(|id| *id != action && kb_binding_ref(cfg, id) == combo)
            .collect();
        for id in conflicts {
            cfg.settings
                .bindings
                .keyboard
                .insert(id.to_string(), String::new());
        }
    }
    cfg.settings
        .bindings
        .keyboard
        .insert(action.to_string(), combo.to_string());
}

pub struct PadInfo {
    pub id: String,
    pub name: String,
    pub relative: bool,
}

fn find_pad<'a>(cfg: &'a Config, id: &str) -> Option<&'a ControllerProfile> {
    cfg.settings
        .bindings
        .controllers
        .iter()
        .find(|c| c.id == id)
}

fn find_pad_mut<'a>(cfg: &'a mut Config, id: &str) -> Option<&'a mut ControllerProfile> {
    cfg.settings
        .bindings
        .controllers
        .iter_mut()
        .find(|c| c.id == id)
}

pub fn pad_list(cfg: &Config) -> Vec<PadInfo> {
    cfg.settings
        .bindings
        .controllers
        .iter()
        .map(|c| PadInfo {
            id: c.id.clone(),
            name: if c.name.trim().is_empty() {
                "Controller".to_string()
            } else {
                c.name.clone()
            },
            relative: c.relative_axis,
        })
        .collect()
}

pub fn pad_name(cfg: &Config, id: &str) -> Option<String> {
    find_pad(cfg, id)
        .map(|c| c.name.clone())
        .filter(|s| !s.trim().is_empty())
}

pub fn pad_exists(cfg: &Config, id: &str) -> bool {
    find_pad(cfg, id).is_some()
}

pub fn pad_binding(cfg: &Config, id: &str, action: &str) -> String {
    find_pad(cfg, id)
        .and_then(|c| c.bindings.get(action))
        .cloned()
        .unwrap_or_default()
}

pub fn set_pad_binding(cfg: &mut Config, id: &str, action: &str, input: &str) {
    if let Some(c) = find_pad_mut(cfg, id) {
        rebind(&mut c.bindings, action, input);
    }
}

/// Put `input` on `action` ("" clears it), taking it off any other action
/// that had it: one input does one thing.
fn rebind(binds: &mut BTreeMap<String, String>, action: &str, input: &str) {
    if !input.is_empty() {
        for (k, v) in binds.iter_mut() {
            if k != action && v == input {
                v.clear();
            }
        }
    }
    binds.insert(action.to_string(), input.to_string());
}

/// What a controller can't do without: move through the library and the
/// menus, pick, and back out. Quick-bind asks for these first.
pub const ESSENTIAL_PAD_ACTIONS: [&str; 4] = ["nav-left", "nav-right", "launch", "back"];

/// The essential actions that binding `input` to `action` on pad `id` ("" to
/// clear it) would leave unbound, counting only those bound now: a profile
/// still being set up can be edited freely. Empty when nothing is lost, or
/// there's no such pad.
pub fn pad_bind_loses(cfg: &Config, id: &str, action: &str, input: &str) -> Vec<&'static str> {
    let Some(c) = find_pad(cfg, id) else {
        return Vec::new();
    };
    let mut after = c.bindings.clone();
    rebind(&mut after, action, input);
    let bound = |m: &BTreeMap<String, String>, a: &str| m.get(a).is_some_and(|v| !v.is_empty());
    ESSENTIAL_PAD_ACTIONS
        .into_iter()
        .filter(|a| bound(&c.bindings, a) && !bound(&after, a))
        .collect()
}

pub fn set_pad_name(cfg: &mut Config, id: &str, name: &str) {
    if let Some(c) = find_pad_mut(cfg, id) {
        c.name = name.to_string();
    }
}

pub fn set_pad_relative(cfg: &mut Config, id: &str, relative: bool) {
    if let Some(c) = find_pad_mut(cfg, id) {
        c.relative_axis = relative;
    }
}

pub fn add_pad(cfg: &mut Config, id: &str, name: &str) {
    if find_pad(cfg, id).is_some() {
        return;
    }
    let mut binds = BTreeMap::new();
    for action in ACTIONS {
        binds.insert(action.id.to_string(), String::new());
    }
    cfg.settings.bindings.controllers.push(ControllerProfile {
        id: id.to_string(),
        name: name.to_string(),
        relative_axis: true,
        bindings: binds,
    });
}

pub fn remove_pad(cfg: &mut Config, id: &str) {
    cfg.settings.bindings.controllers.retain(|c| c.id != id);
}
