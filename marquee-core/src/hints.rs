//! Context-sensitive bottom legend items, built from whichever input source
//! (controller profile or keyboard) was used most recently.

use crate::config::{self, Config};
use crate::input_fmt::{pretty_kb, pretty_pad};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HintItem {
    pub key: String,
    pub label: &'static str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Legends {
    pub pad: bool,
    pub library: Vec<HintItem>,
    pub panel: Vec<HintItem>,
    pub hub: Vec<HintItem>,
    pub dialog: Vec<HintItem>,
    pub controls: Vec<HintItem>,
    pub capture_kb: Vec<HintItem>,
    pub capture_pad: Vec<HintItem>,
    pub capture_self: Vec<HintItem>,
}

pub trait BindSource {
    fn raw(&self, action: &str) -> String;
    fn pretty(&self, raw: &str) -> String;
    fn is_pad(&self) -> bool;
}

struct ConfigBinds<'a> {
    cfg: &'a Config,
    pad: Option<&'a str>,
}

impl BindSource for ConfigBinds<'_> {
    fn raw(&self, action: &str) -> String {
        match self.pad {
            Some(id) => config::pad_binding(self.cfg, id, action),
            None => config::kb_binding(self.cfg, action),
        }
    }

    fn pretty(&self, raw: &str) -> String {
        if self.pad.is_some() {
            pretty_pad(raw)
        } else {
            pretty_kb(raw)
        }
    }

    fn is_pad(&self) -> bool {
        self.pad.is_some()
    }
}

pub fn legends_for(cfg: &Config, active_pad_id: Option<&str>) -> Legends {
    let resolved_pad = match active_pad_id {
        Some(id) if config::pad_exists(cfg, id) => Some(id.to_string()),
        None => None,
        Some(_) => cfg
            .settings
            .bindings
            .controllers
            .first()
            .map(|c| c.id.clone()),
    };
    let binds = ConfigBinds {
        cfg,
        pad: resolved_pad.as_deref(),
    };
    build_legends(&binds)
}

fn one(b: &impl BindSource, action: &str) -> Option<String> {
    let raw = b.raw(action);
    (!raw.is_empty()).then(|| b.pretty(&raw))
}

fn pair(b: &impl BindSource, neg: &str, pos: &str) -> Option<String> {
    let (rn, rp) = (b.raw(neg), b.raw(pos));
    if b.is_pad() {
        let axis = |r: &str| {
            r.strip_prefix('a')
                .and_then(|x| x.strip_suffix(['+', '-']))
                .map(str::to_string)
        };
        if let Some(n) = axis(&rn).filter(|n| axis(&rp).as_ref() == Some(n)) {
            return Some(format!("Axis {n}"));
        }
    }
    match (rn.is_empty(), rp.is_empty()) {
        (true, true) => None,
        (false, true) => Some(b.pretty(&rn)),
        (true, false) => Some(b.pretty(&rp)),
        (false, false) => {
            let (a, z) = (b.pretty(&rn), b.pretty(&rp));
            let sep = if a.chars().count() == 1 && z.chars().count() == 1 {
                " "
            } else {
                " / "
            };
            Some(format!("{a}{sep}{z}"))
        }
    }
}

pub fn build_legends(b: &impl BindSource) -> Legends {
    let horizontal = pair(b, "nav-left", "nav-right");
    let vertical = pair(b, "nav-up", "nav-down");
    let has_vertical = !b.raw("nav-up").is_empty() && !b.raw("nav-down").is_empty();
    let accept = one(b, "launch");
    let back = one(b, "back");
    let push = |v: &mut Vec<HintItem>, key: Option<String>, label| {
        if let Some(k) = key {
            v.push(HintItem { key: k, label });
        }
    };

    let mut library = Vec::new();
    push(&mut library, horizontal.clone(), "Browse");
    push(&mut library, accept.clone(), "Play");
    push(&mut library, one(b, "edit"), "Edit");
    push(&mut library, one(b, "favorite"), "Favorite");
    push(&mut library, one(b, "settings"), "Settings");
    push(&mut library, one(b, "search"), "Search");

    let mut panel = Vec::new();
    if has_vertical {
        push(&mut panel, vertical.clone(), "Move");
        push(&mut panel, horizontal.clone(), "Change");
    } else {
        push(&mut panel, horizontal.clone(), "Move");
    }
    push(&mut panel, accept.clone(), "Select");
    push(&mut panel, back.clone(), "Back");

    let mut hub = Vec::new();
    push(&mut hub, horizontal.clone(), "Move");
    push(&mut hub, accept.clone(), "Select");
    push(&mut hub, back.clone(), "Back");

    let mut dialog = Vec::new();
    push(&mut dialog, horizontal.clone(), "Choose");
    push(&mut dialog, accept.clone(), "Confirm");
    push(&mut dialog, back.clone(), "Cancel");

    let mut controls = Vec::new();
    if has_vertical {
        push(&mut controls, vertical, "Move");
        push(&mut controls, horizontal.clone(), "Edit / clear");
    } else {
        push(&mut controls, horizontal, "Move");
    }
    push(&mut controls, accept, "Select / bind");
    push(&mut controls, back.clone(), "Back");

    let cancel = if b.is_pad() {
        back
    } else {
        Some("Esc".to_string())
    };
    let mut capture_kb = vec![HintItem {
        key: "Any key".into(),
        label: "New bind",
    }];
    push(&mut capture_kb, cancel.clone(), "Cancel");
    let mut capture_pad = vec![HintItem {
        key: "Any button".into(),
        label: "New bind",
    }];
    push(&mut capture_pad, cancel, "Cancel");
    let capture_self = vec![HintItem {
        key: "Any button".into(),
        label: "New bind",
    }];

    Legends {
        pad: b.is_pad(),
        library,
        panel,
        hub,
        dialog,
        controls,
        capture_kb,
        capture_pad,
        capture_self,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake {
        pad: bool,
        binds: HashMap<&'static str, &'static str>,
    }

    impl BindSource for Fake {
        fn raw(&self, action: &str) -> String {
            self.binds.get(action).copied().unwrap_or("").to_string()
        }

        fn pretty(&self, raw: &str) -> String {
            if self.pad {
                pretty_pad(raw)
            } else {
                pretty_kb(raw)
            }
        }

        fn is_pad(&self) -> bool {
            self.pad
        }
    }

    fn labels(v: &[HintItem]) -> Vec<String> {
        v.iter().map(|i| format!("{}={}", i.key, i.label)).collect()
    }

    #[test]
    fn keyboard_legends_follow_the_binds() {
        let kb = Fake {
            pad: false,
            binds: [
                ("nav-left", "ArrowLeft"),
                ("nav-right", "ArrowRight"),
                ("nav-up", "ArrowUp"),
                ("nav-down", "ArrowDown"),
                ("launch", "Enter"),
                ("back", "Escape"),
                ("settings", "S"),
            ]
            .into(),
        };
        let l = build_legends(&kb);
        assert_eq!(
            labels(&l.library),
            ["← →=Browse", "Enter=Play", "S=Settings"]
        );
        assert_eq!(
            labels(&l.panel),
            ["↑ ↓=Move", "← →=Change", "Enter=Select", "Esc=Back"]
        );
        assert_eq!(labels(&l.capture_kb), ["Any key=New bind", "Esc=Cancel"]);
    }

    #[test]
    fn turntable_axis_collapses_into_one_hint() {
        let pad = Fake {
            pad: true,
            binds: [
                ("nav-left", "a0-"),
                ("nav-right", "a0+"),
                ("launch", "b0"),
                ("back", "b1"),
            ]
            .into(),
        };
        let l = build_legends(&pad);
        assert!(l.pad);
        assert_eq!(labels(&l.library), ["Axis 0=Browse", "Btn 0=Play"]);
        assert_eq!(
            labels(&l.capture_pad),
            ["Any button=New bind", "Btn 1=Cancel"]
        );
    }
}
