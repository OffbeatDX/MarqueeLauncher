//! Process-wide state for the tray app.
//!
//! A window procedure is a bare `extern "system" fn` and can't capture, so the
//! state it needs has to be reachable from a static. Same shape as the
//! launcher's `display_watch`/`gamepad::hid` message windows, but with more in
//! it: the shared settings, the live volume block, and the cached registration
//! state the menu is built from.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use marquee_asio_admin::reg::{self, RegStatus};
use marquee_asio_shared::{SharedSettings, VolumeShare};

pub const APP_NAME: &str = "Marquee ASIO";
pub const APP_VERSION: &str = match option_env!("APP_VERSION") {
    Some(v) => v,
    None => "dev",
};

pub struct App {
    pub asio: SharedSettings,
    /// Live gains the running driver reads. Held for the process lifetime: the
    /// section dies with its last handle, so holding one is what lets an app
    /// pick up levels set before it opened the driver.
    pub volume: Option<VolumeShare>,
    status: Mutex<RegStatus>,
    startup_error: Mutex<Option<String>>,
    /// Set while an elevated (un)register is in flight, so the menu can grey
    /// out and a second click can't start another.
    busy: AtomicBool,
}

static APP: OnceLock<App> = OnceLock::new();

impl App {
    /// Build the process state. Called once, before the window exists.
    pub fn init() -> &'static App {
        let asio = SharedSettings::load();
        // Publish the saved levels, unless another app already owns the live
        // ones (see open_volume).
        let volume = asio.open_volume();
        // An update of this app may have shipped a newer driver than the one
        // registered. Registered drivers are brought up to date silently; one
        // that isn't registered is left alone.
        let startup_error = match reg::auto_update() {
            reg::AutoUpdate::Failed(e) => Some(e),
            _ => None,
        };
        let app = App {
            asio,
            volume,
            status: Mutex::new(reg::status()),
            startup_error: Mutex::new(startup_error),
            busy: AtomicBool::new(false),
        };
        APP.get_or_init(|| app)
    }

    /// Any update error encountered at startup before the tray icon existed.
    pub fn take_startup_error(&self) -> Option<String> {
        self.startup_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// The state, once [`App::init`] has run.
    pub fn get() -> &'static App {
        APP.get()
            .expect("App::init must run before anything touches the state")
    }

    pub fn status(&self) -> RegStatus {
        self.status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Re-read the registry. The launcher can register or unregister behind our
    /// back, so this is polled as well as called after our own actions.
    /// Returns true if the state changed and the UI needs redrawing.
    pub fn refresh_status(&self) -> bool {
        let next = reg::status();
        let mut cur = self
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *cur == next {
            return false;
        }
        *cur = next;
        true
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::Acquire)
    }

    /// Claim the busy flag, or report that someone already has it.
    pub fn try_begin_busy(&self) -> bool {
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn end_busy(&self) {
        self.busy.store(false, Ordering::Release);
    }

    pub fn registered(&self) -> bool {
        self.status().is_registered()
    }

    /// Retry a driver update that was waiting for an app to release the files.
    /// Cheap, and a no-op unless an update is pending: in particular not while
    /// a newer build's driver is installed, which this app must leave alone.
    pub fn retry_pending_update(&self) -> Option<reg::AutoUpdate> {
        if self.status() == RegStatus::UpdatePending {
            Some(reg::auto_update())
        } else {
            None
        }
    }

    /// Refresh `asio.json` from the current settings, so the next app that
    /// opens the driver picks them up. Another front end may also write this
    /// file before it starts something itself; this is the path for every
    /// other ASIO host.
    pub fn publish_driver_config(&self) {
        self.asio.flush();
        let _ = self.asio.poll();
        let cfg = self.asio.get().to_config(None);
        let path = marquee_asio_shared::config_path();
        let _ = marquee_asio_shared::atomic_write_json(&path, &cfg);
    }

    /// Set one of the two levels: audible immediately through the shared block,
    /// durable through the debounced settings write.
    pub fn set_volume(&self, output: bool, percent: i32) -> u32 {
        self.asio.set_volume(self.volume.as_ref(), output, percent)
    }
}
