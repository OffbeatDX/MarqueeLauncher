use crate::config::Config;
use crate::state::{mutate_library, mutate_settings};
use crate::ui_model::finish_save;
use crate::AppWindow;
use std::cell::RefCell;
use std::rc::Rc;

pub(crate) fn persist_settings(
    app: Option<&AppWindow>,
    cfg: &Rc<RefCell<Config>>,
    f: impl FnOnce(&mut Config),
) {
    finish_save(app, "settings", mutate_settings(cfg, f));
}

pub(crate) fn persist_settings_weak(
    app_weak: &slint::Weak<AppWindow>,
    cfg: &Rc<RefCell<Config>>,
    f: impl FnOnce(&mut Config),
) {
    if let Some(app) = app_weak.upgrade() {
        persist_settings(Some(&app), cfg, f);
    } else {
        crate::config::report_save("settings", mutate_settings(cfg, f));
    }
}

pub(crate) fn persist_library(
    app: Option<&AppWindow>,
    cfg: &Rc<RefCell<Config>>,
    f: impl FnOnce(&mut Config),
) {
    finish_save(app, "library", mutate_library(cfg, f));
}
