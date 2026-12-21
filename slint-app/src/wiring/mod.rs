pub(crate) mod asio;
pub(crate) mod controls;
pub(crate) mod editors;
pub(crate) mod exit;
pub(crate) mod games;
pub(crate) mod hero;
pub(crate) mod launch;
pub(crate) mod launcher_updates;
pub(crate) mod persist;
pub(crate) mod pin;
pub(crate) mod quickbind;
pub(crate) mod scan;
pub(crate) mod second_screen;
pub(crate) mod selection;
pub(crate) mod session;
pub(crate) mod settings;
pub(crate) mod sounds;
pub(crate) mod spice2tux_import;
pub(crate) mod spice_worker;
pub(crate) mod stats;
pub(crate) mod steam_import;

use crate::state::State;
use crate::AppWindow;

/// Returns the timers that must outlive this call — a dropped `slint::Timer`
/// stops firing, so `main` binds them for the process lifetime.
pub fn install_all(
    app: &AppWindow,
    st: &State,
) -> (slint::Timer, (slint::Timer, std::rc::Rc<slint::Timer>)) {
    exit::install(app, st, false);
    launch::install(app, st);
    session::install(app);
    games::install(app, st);
    settings::install(app, st);
    launcher_updates::install(app);
    sounds::install(app, st);
    let asio_watch = asio::install(app, st);
    editors::install(app, st);
    controls::install(app, st);
    hero::install(app, st);
    stats::install(app, st);
    scan::install(app, st);
    steam_import::install(app, st);
    spice2tux_import::install(app, st);
    pin::install(app, st);
    selection::install(app, st);
    quickbind::install(app, st);
    (asio_watch, second_screen::install(app, st))
}

/// Wire every UI callback without spawning physical HID polling or real-monitor
/// second-screen timers. Used by headless end-to-end tests.
pub(crate) fn install_headless(app: &AppWindow, st: &State) -> slint::Timer {
    exit::install(app, st, true);
    launch::install(app, st);
    session::install(app);
    games::install(app, st);
    settings::install(app, st);
    launcher_updates::install_headless(app);
    sounds::install(app, st);
    let asio_watch = asio::install_headless(app, st);
    editors::install(app, st);
    controls::install_with_hid(app, st, false);
    hero::install(app, st);
    stats::install(app, st);
    scan::install(app, st);
    steam_import::install(app, st);
    spice2tux_import::install(app, st);
    pin::install(app, st);
    selection::install(app, st);
    quickbind::install(app, st);
    asio_watch
}
