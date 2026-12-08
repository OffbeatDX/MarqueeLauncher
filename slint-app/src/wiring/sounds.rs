//! Interface sounds (an experiment, see `sound/`): the two Settings controls,
//! and the open/close sounds for panels and dialogs.

use super::persist::persist_settings;
use crate::config::Settings;
use crate::sound::{self, Cue, LEVELS};
use crate::state::State;
use crate::ui_model::string_model;
use crate::{AppWindow, Sounds};
use slint::ComponentHandle;
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

/// A panel opening or closing only sounds when someone did it: input this
/// recent. Keeps quiet a dialog the launcher raises or drops on its own.
const BY_HAND: Duration = Duration::from_millis(1500);

pub(crate) fn install(app: &AppWindow, st: &State) {
    let cfg = &st.cfg;
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Sounds>().on_toggled(move |on| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            persist_settings(Some(&app), &cfg, |c| c.settings.ui_sounds = on);
            apply(&app, &cfg.borrow().settings);
            if on {
                sound::play(Cue::Open);
            }
        });
    }
    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Sounds>().on_level_selected(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let level = i.clamp(0, LEVELS.len() as i32 - 1) as u32;
            persist_settings(Some(&app), &cfg, |c| c.settings.ui_sound_level = level);
            apply(&app, &cfg.borrow().settings);
            // A sample at the new level.
            sound::play(Cue::Open);
        });
    }
    {
        let depth = Rc::new(Cell::new(0));
        app.on_overlay_depth_changed(move |now| {
            let before = depth.replace(now);
            if !crate::attract::input_within(BY_HAND) {
                return;
            }
            if now > before {
                sound::play(Cue::Open);
            } else if now < before {
                sound::play(Cue::Close);
            }
        });
    }
}

/// Project the settings into the panel and the sound module (startup, a
/// reload, and either control changing).
pub(crate) fn apply(app: &AppWindow, s: &Settings) {
    let level = if (s.ui_sound_level as usize) < LEVELS.len() {
        s.ui_sound_level
    } else {
        sound::DEFAULT_LEVEL
    };
    let g = app.global::<Sounds>();
    g.set_level_names(string_model(LEVELS.iter().map(|l| l.0)));
    g.set_level_index(level as i32);
    g.set_enabled(s.ui_sounds);
    sound::configure(s.ui_sounds, level);
}
