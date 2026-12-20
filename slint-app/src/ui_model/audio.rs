//! Settings are projected immediately. Workers return only machine state, so a
//! slow probe can never replay an old gain or undo a more recent picker edit.
use super::{string_model, AppWindow, Audio};
use crate::{asio_reg, audiodev, Nav, SettingsSlot};
use marquee_asio_shared::{AsioSettings, BUFFER_CHOICES};
use slint::{ComponentHandle, Model};
use std::cell::RefCell;

#[derive(Default)]
struct Devices {
    endpoints: Vec<audiodev::AudioDev>,
    drivers: Vec<String>,
}

impl Devices {
    fn mirror_id(&self, index: i32) -> Option<String> {
        match index {
            0 => Some(String::new()),
            1.. => self.endpoints.get(index as usize - 1).map(|d| d.id.clone()),
            _ => None,
        }
    }

    fn driver_name(&self, index: i32) -> Option<String> {
        self.drivers.get(usize::try_from(index).ok()?).cloned()
    }

    // A controller selection can remain uncommitted across a refresh. In
    // particular, a missing endpoint must cancel the edit, not select Off.
    fn remap_pending(&self, next: &Self, slot: SettingsSlot, index: i32) -> i32 {
        let row = match slot {
            SettingsSlot::AudioDriver => self
                .driver_name(index)
                .and_then(|name| next.drivers.iter().position(|d| *d == name)),
            SettingsSlot::AudioMirror if index > 0 => self.mirror_id(index).and_then(|id| {
                next.endpoints
                    .iter()
                    .position(|d| d.id == id)
                    .map(|i| i + 1)
            }),
            _ => return index,
        };
        row.map_or(-1, |i| i as i32)
    }

    fn indices(&self, selection: &Selection) -> (i32, i32) {
        let mirror = audiodev::index_of(&self.endpoints, &selection.mirror);
        let driver = self.drivers.iter().position(|d| *d == selection.driver);
        (mirror, driver.map_or(-1, |i| i as i32))
    }
}

#[derive(Default, PartialEq)]
struct Selection {
    mirror: String,
    driver: String,
}

#[derive(Default, Clone, Copy, Debug, PartialEq)]
struct Request {
    devices: bool,
    finish_registration: bool,
}

#[derive(Default)]
struct Panel {
    headless: bool,
    devices: Devices,
    selection: Selection,
    running: bool,
    pending: Option<Request>,
}

impl Panel {
    // At most one probe and one merged follow-up. A periodic tick can be
    // dropped, but an explicit refresh may follow a registration or reload.
    fn start(&mut self, request: Request) -> bool {
        if self.headless {
            return false;
        }
        if self.running {
            let pending = self.pending.get_or_insert_default();
            pending.devices |= request.devices;
            pending.finish_registration |= request.finish_registration;
            return false;
        }
        self.running = true;
        true
    }

    fn finish(&mut self) -> Option<Request> {
        self.running = false;
        self.pending.take()
    }

    fn select(&mut self, settings: &AsioSettings) -> bool {
        let next = Selection {
            mirror: if settings.mirror_enabled {
                settings.mirror_device_id.clone()
            } else {
                String::new()
            },
            driver: settings.output_asio_driver.clone(),
        };
        let changed = self.selection != next;
        self.selection = next;
        changed
    }

    fn show_selection(&self, app: &AppWindow) {
        let (mirror, driver) = self.devices.indices(&self.selection);
        let audio = app.global::<Audio>();
        audio.set_mirror_index(mirror);
        audio.set_driver_index(driver);
    }
}

// Keep the cache scoped to the window, including when headless tests mount
// successive windows without running an event loop to drain old callbacks.
thread_local! {
    static PANELS: RefCell<Vec<(slint::Weak<AppWindow>, Panel)>> = const { RefCell::new(Vec::new()) };
}

fn with_panel<T>(app: &AppWindow, f: impl FnOnce(&mut Panel) -> T) -> T {
    PANELS.with_borrow_mut(|panels| {
        panels.retain(|(owner, _)| owner.upgrade().is_some());
        for (owner, panel) in panels.iter_mut() {
            if owner
                .upgrade()
                .is_some_and(|w| std::ptr::eq(w.window(), app.window()))
            {
                return f(panel);
            }
        }
        let mut panel = Panel::default();
        let result = f(&mut panel);
        panels.push((app.as_weak(), panel));
        result
    })
}

/// Set before the first config projection, which precedes callback wiring.
pub(crate) fn set_headless(app: &AppWindow) {
    with_panel(app, |p| p.headless = true);
}

pub(crate) fn is_headless(app: &AppWindow) -> bool {
    with_panel(app, |p| p.headless)
}

pub(crate) fn mirror_id(app: &AppWindow, index: i32) -> Option<String> {
    with_panel(app, |p| p.devices.mirror_id(index))
}

pub(crate) fn driver_name(app: &AppWindow, index: i32) -> Option<String> {
    with_panel(app, |p| p.devices.driver_name(index))
}

pub(crate) fn sync_selection(app: &AppWindow, settings: &AsioSettings) -> bool {
    with_panel(app, |p| {
        let changed = p.select(settings);
        p.show_selection(app);
        changed
    })
}

/// Returns whether a peer changed routing, which may refer to a new device.
pub(crate) fn sync_settings(app: &AppWindow, settings: &AsioSettings) -> bool {
    let audio = app.global::<Audio>();
    let cap = marquee_asio_shared::volume::MAX_PERCENT;
    audio.set_output_volume(settings.output_volume.min(cap) as i32);
    audio.set_loopback_volume(settings.loopback_volume.min(cap) as i32);
    audio.set_buffer_index(
        BUFFER_CHOICES
            .iter()
            .position(|&f| f == settings.buffer_frames)
            .unwrap_or(0) as i32,
    );
    sync_selection(app, settings)
}

pub(super) fn apply_audio(app: &AppWindow, settings: &AsioSettings) {
    let audio = app.global::<Audio>();
    if audio.get_buffer_options().row_count() == 0 {
        audio.set_buffer_options(string_model(BUFFER_CHOICES.iter().map(|&frames| {
            if frames == 0 {
                "Auto".to_string()
            } else {
                frames.to_string()
            }
        })));
        if audio.get_mirror_options().row_count() == 0 {
            audio.set_mirror_options(string_model(["Off"]));
        }
    }
    if is_headless(app) {
        // Screenshot fixtures populate the entire card directly, including
        // indices for rows that have no corresponding machine snapshot.
        if !audio.get_available() {
            sync_settings(app, settings);
        }
        return;
    }
    audio.set_available(asio_reg::embedded_available());
    sync_settings(app, settings);
    refresh_devices(app);
}

pub(crate) fn refresh_devices(app: &AppWindow) {
    request(
        app,
        Request {
            devices: true,
            ..Request::default()
        },
    );
}

pub(crate) fn refresh_asio_reg_status(app: &AppWindow) {
    request(app, Request::default());
}

#[cfg(any(windows, test))]
pub(crate) fn poll_status(app: &AppWindow) {
    if !with_panel(app, |p| p.running) {
        refresh_asio_reg_status(app);
    }
}

pub(crate) fn registration_finished(app: &AppWindow) {
    request(
        app,
        Request {
            devices: false,
            finish_registration: true,
        },
    );
}

struct Probe {
    devices: Option<Devices>,
    status: asio_reg::RegStatus,
    label: String,
    last_session: String,
}

impl Probe {
    fn read(devices: bool) -> Self {
        let devices = devices.then(|| Devices {
            endpoints: audiodev::snapshot(),
            drivers: asio_reg::list_downstream_drivers(),
        });
        let status = asio_reg::status();
        let label = status.label_with_owner();
        let last_session = std::fs::read_to_string(marquee_asio_shared::status_path())
            .ok()
            .and_then(|s| serde_json::from_str::<marquee_asio_shared::AsioStatus>(&s).ok())
            .and_then(|s| s.summary())
            .unwrap_or_default();
        Self {
            devices,
            status,
            label,
            last_session,
        }
    }

    fn apply(self, app: &AppWindow, finish_registration: bool) {
        use asio_reg::RegStatus;
        let audio = app.global::<Audio>();
        if let Some(devices) = self.devices {
            let nav = app.global::<Nav>();
            let pending = nav.get_settings_pending();
            if pending >= 0 {
                let remapped = with_panel(app, |p| {
                    p.devices
                        .remap_pending(&devices, nav.get_settings(), pending)
                });
                if remapped != pending {
                    nav.set_settings_pending(remapped);
                }
            }
            audio.set_mirror_options(string_model(audiodev::mirror_options(&devices.endpoints)));
            audio.set_driver_options(string_model(devices.drivers.iter().map(String::as_str)));
            with_panel(app, |p| {
                p.devices = devices;
                p.show_selection(app);
            });
        }
        // A probe started before the elevation prompt may arrive afterwards.
        if audio.get_reg_busy() && !finish_registration {
            return;
        }
        audio.set_available(self.status != RegStatus::Unavailable);
        let registered = self.status.is_registered();
        let changed = audio.get_registered() != registered;
        audio.set_registered(registered);
        audio.set_reg_status(self.label.into());
        audio.set_reg_action(
            match self.status {
                RegStatus::NotRegistered => "Install",
                RegStatus::Stale(_) => "Update",
                _ => "",
            }
            .into(),
        );
        audio.set_last_session(self.last_session.into());
        if changed {
            app.invoke_mirror_changed();
        }
    }
}

fn request(app: &AppWindow, work: Request) {
    if !with_panel(app, |p| p.start(work)) {
        return;
    }
    let weak = app.as_weak();
    if let Err(e) = std::thread::Builder::new()
        .name("asio-probe".into())
        .spawn(move || {
            let probe = std::panic::catch_unwind(|| Probe::read(work.devices));
            let _ = weak.upgrade_in_event_loop(move |app| {
                match probe {
                    Ok(result) => result.apply(&app, work.finish_registration),
                    Err(_) => log::warn!("ASIO settings probe panicked"),
                }
                complete(&app, work);
            });
        })
    {
        log::warn!("Cannot start ASIO settings probe: {e}");
        complete(app, work);
    }
}

fn complete(app: &AppWindow, work: Request) {
    if work.finish_registration {
        app.global::<Audio>().set_reg_busy(false);
    }
    if let Some(next) = with_panel(app, Panel::finish) {
        request(app, next);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_projection_and_refresh_leave_fake_machine_state_alone() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        set_headless(&app);
        let audio = app.global::<Audio>();
        audio.set_available(true);
        audio.set_registered(true);
        audio.set_driver_options(string_model(["Test driver"]));
        audio.set_mirror_options(string_model(["Off", "Test endpoint"]));
        audio.set_driver_index(0);
        audio.set_mirror_index(1);
        audio.set_loopback_volume(85);
        apply_audio(&app, &AsioSettings::default());
        poll_status(&app);
        refresh_devices(&app);
        assert!(audio.get_available() && audio.get_registered());
        assert_eq!(audio.get_driver_options().row_count(), 1);
        assert_eq!(audio.get_mirror_options().row_count(), 2);
        assert_eq!(audio.get_driver_index(), 0);
        assert_eq!(audio.get_mirror_index(), 1);
        assert_eq!(audio.get_loopback_volume(), 85);
        assert_eq!(audio.get_buffer_options().row_count(), BUFFER_CHOICES.len());
        with_panel(&app, |p| assert!(!p.running && p.pending.is_none()));
        assert!(!is_headless(&AppWindow::new().unwrap()));
    }

    #[test]
    fn snapshots_follow_pending_identities_and_notify_only_registration_transitions() {
        use asio_reg::RegStatus;
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        set_headless(&app);
        let nav = app.global::<Nav>();
        let notifications = std::rc::Rc::new(std::cell::Cell::new(0));
        let count = notifications.clone();
        app.on_mirror_changed(move || count.set(count.get() + 1));
        let apply = |ids: &[&str], status| {
            Probe {
                devices: Some(Devices {
                    endpoints: ids
                        .iter()
                        .map(|id| audiodev::AudioDev {
                            id: (*id).into(),
                            name: "Identical label".into(),
                        })
                        .collect(),
                    drivers: ids.iter().map(|id| (*id).into()).collect(),
                }),
                status,
                label: String::new(),
                last_session: String::new(),
            }
            .apply(&app, false);
        };
        apply(&["a", "b"], RegStatus::Registered);
        nav.set_settings(SettingsSlot::AudioDriver);
        nav.set_settings_pending(0);
        apply(&["b", "a"], RegStatus::Registered);
        assert_eq!(nav.get_settings_pending(), 1);
        apply(&["b", "c"], RegStatus::Registered);
        assert_eq!(nav.get_settings_pending(), -1);
        nav.set_settings(SettingsSlot::AudioMirror);
        nav.set_settings_pending(2);
        apply(&["c", "b"], RegStatus::Registered);
        assert_eq!(nav.get_settings_pending(), 1);
        apply(&["a", "b"], RegStatus::Registered);
        assert_eq!(nav.get_settings_pending(), -1);
        nav.set_settings_pending(0);
        apply(&[], RegStatus::Registered);
        assert_eq!(nav.get_settings_pending(), 0);
        assert_eq!(notifications.get(), 1);
        nav.set_settings(SettingsSlot::AudioBuffer);
        nav.set_settings_pending(3);
        apply(&[], RegStatus::NotRegistered);
        assert_eq!(nav.get_settings_pending(), 3);
        assert_eq!(notifications.get(), 2);
    }

    #[test]
    fn overlapping_refreshes_keep_one_follow_up_with_all_requested_work() {
        let mut panel = Panel::default();
        assert!(panel.start(Request::default()));
        for _ in 0..10 {
            assert!(!panel.start(Request {
                devices: true,
                finish_registration: false
            }));
            assert!(!panel.start(Request {
                devices: false,
                finish_registration: true
            }));
            assert!(!panel.start(Request::default()));
        }
        let next = panel.finish().unwrap();
        assert!(next.devices && next.finish_registration);
        assert!(panel.start(next));
        assert_eq!(panel.finish(), None);
        assert!(!panel.running);
    }

    #[test]
    fn tray_gain_and_buffer_changes_do_not_request_devices() {
        let mut panel = Panel::default();
        let mut settings = AsioSettings {
            output_asio_driver: "Interface".into(),
            mirror_enabled: true,
            mirror_device_id: "endpoint".into(),
            ..AsioSettings::default()
        };
        assert!(panel.select(&settings));
        settings.output_volume = 55;
        settings.loopback_volume = 74;
        settings.revision += 1;
        assert!(!panel.select(&settings));
        settings.buffer_frames = 256;
        assert!(!panel.select(&settings));
        settings.mirror_device_id = "new endpoint".into();
        assert!(panel.select(&settings));
    }

    #[test]
    fn picker_ids_follow_displayed_rows_and_latest_edit_survives_reordering() {
        let devices = Devices {
            endpoints: ["a", "b"]
                .map(|id| audiodev::AudioDev {
                    id: id.into(),
                    name: "Same label".into(),
                })
                .to_vec(),
            drivers: vec!["One".into(), "Two".into()],
        };
        let mut panel = Panel {
            devices,
            ..Panel::default()
        };
        assert_eq!(panel.devices.mirror_id(0).as_deref(), Some(""));
        assert_eq!(panel.devices.mirror_id(-1), None);
        assert_eq!(panel.devices.mirror_id(3), None);
        assert_eq!(panel.devices.driver_name(-1), None);
        assert_eq!(panel.devices.driver_name(2), None);
        assert_eq!(panel.devices.indices(&panel.selection), (0, -1));
        let selected = AsioSettings {
            mirror_enabled: true,
            mirror_device_id: panel.devices.mirror_id(2).unwrap(),
            output_asio_driver: panel.devices.driver_name(0).unwrap(),
            ..AsioSettings::default()
        };
        assert_eq!(selected.mirror_device_id, "b");
        assert_eq!(selected.output_asio_driver, "One");
        panel.select(&selected);
        assert_eq!(panel.devices.indices(&panel.selection), (2, 0));
        panel.devices.endpoints.reverse();
        panel.devices.drivers.reverse();
        assert_eq!(panel.devices.indices(&panel.selection), (1, 1));
    }
}
