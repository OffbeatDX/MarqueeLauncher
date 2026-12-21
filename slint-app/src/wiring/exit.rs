//! Both native close requests go through the same kiosk PIN gate as the power
//! button, restoring the window if minimized and returning to a running game if
//! the PIN prompt is cancelled.
use crate::{config, state::State, AppWindow, GuardedAction, Kiosk, Prefs, QuickBind, Selection};
use marquee_asio_shared::SharedSettings;
use slint::ComponentHandle;

pub(crate) fn request(app: &AppWindow) {
    let prefs = app.global::<Prefs>();
    if app.get_pin_open()
        || app.get_migration_offer()
        || app.global::<QuickBind>().get_open()
        || app.global::<Selection>().get_confirm_open()
        || prefs.get_spice_updating()
        || app.get_preparing()
    {
        return;
    }
    if app.window().is_minimized() || super::session::is_main_minimized() {
        app.set_return_to_game(app.get_running());
        super::session::restore_main(app);
    }
    app.global::<Kiosk>().invoke_guarded(GuardedAction::Quit);
}

pub(super) fn install(app: &AppWindow, st: &State, headless: bool) {
    let weak = app.as_weak();
    app.on_resume_after_exit_prompt(move || {
        let Some(app) = weak.upgrade() else { return };
        if app.get_return_to_game() && !app.get_pin_open() {
            app.set_return_to_game(false);
            if app.get_running() && !headless {
                super::session::minimise_main(&app);
            }
        }
    });
    let weak = app.as_weak();
    app.window().on_close_requested(move || {
        if let Some(app) = weak.upgrade() {
            request(&app);
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    let asio = st.asio.clone();
    app.on_quit(move || {
        for error in flush(&asio) {
            log::error!("Unsaved changes on exit: {error}");
        }
        if !headless {
            let _ = slint::quit_event_loop();
        }
    });
}

pub(crate) fn flush(asio: &SharedSettings) -> Vec<String> {
    let mut errors = config::flush_saves_checked().err().unwrap_or_default();
    if let Err(error) = asio.flush_checked() {
        errors.push(error);
    }
    errors
}
