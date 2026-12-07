//! The button legend along the bottom of the main window: delegates pure
//! context legend computation to `marquee_core::hints` and projects the result
//! into the Slint `Hints` global.

use crate::config::{self, Config};
use crate::{gamepad, AppWindow, HintItem, Hints};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

/// The input the legend is labelled for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Source {
    /// Nothing pressed yet this session: a pad if one is set up (a cabinet is
    /// driven by pad), else the keyboard.
    Unknown,
    Keyboard,
    Pad(Arc<str>),
}

thread_local! {
    static SOURCE: RefCell<Source> = const { RefCell::new(Source::Unknown) };
}

/// Note where an action came from; relabels the legend when that changes
/// (through `Hints.refresh`, which has the config).
pub(crate) fn note_origin(app: &AppWindow, origin: &gamepad::Origin) {
    let src = match &origin.pad {
        Some(id) => Source::Pad(id.clone()),
        None => Source::Keyboard,
    };
    let changed = SOURCE.with(|s| {
        let mut s = s.borrow_mut();
        let changed = *s != src;
        *s = src;
        changed
    });
    if changed {
        app.global::<Hints>().invoke_refresh();
    }
}

/// Rebuild every context's legend for the current source (after a bind
/// changes, or the source does).
pub(crate) fn refresh_hints(app: &AppWindow, cfg: &Config) {
    let src = SOURCE.with(|s| s.borrow().clone());
    let pad = match src {
        Source::Pad(id) if config::pad_exists(cfg, &id) => Some(id.to_string()),
        Source::Unknown => cfg
            .settings
            .bindings
            .controllers
            .first()
            .map(|c| c.id.clone()),
        _ => None,
    };
    let l = marquee_core::hints::legends_for(cfg, pad.as_deref());
    let hints = app.global::<Hints>();
    hints.set_pad(l.pad);
    hints.set_pad_id(pad.as_deref().unwrap_or("").into());
    hints.set_library(model(l.library));
    hints.set_panel(model(l.panel));
    hints.set_hub(model(l.hub));
    hints.set_dialog(model(l.dialog));
    hints.set_controls(model(l.controls));
    hints.set_capture_kb(model(l.capture_kb));
    hints.set_capture_pad(model(l.capture_pad));
    hints.set_capture_self(model(l.capture_self));
}

fn model(items: Vec<marquee_core::hints::HintItem>) -> ModelRc<HintItem> {
    ModelRc::from(Rc::new(VecModel::from(
        items
            .into_iter()
            .map(|item| HintItem {
                key: item.key.into(),
                label: item.label.into(),
            })
            .collect::<Vec<_>>(),
    )))
}
