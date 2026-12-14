use super::persist::persist_settings;
use crate::config::{self, Config};
use crate::state::{mutate_settings, State};
use crate::ui_model::*;
use crate::{gamepad, AppWindow, Attract, Controls, Hints, LiveDevice, QuickBind, ToastKind};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

const FORCE_STOP_ACTION: &str = "__force_stop";

fn edit_force_stop(app: &AppWindow, cfg: &Rc<RefCell<Config>>, combo: &str) {
    let result = crate::hotkey::apply(app, combo);
    finish_force_stop_edit(app, combo, result, || {
        persist_settings(Some(app), cfg, |c| {
            combo.clone_into(&mut c.settings.force_stop_hotkey);
        });
    });
}

fn finish_force_stop_edit(
    app: &AppWindow,
    combo: &str,
    result: Result<(), String>,
    save: impl FnOnce(),
) {
    // End capture even on rejection so the previous binding is visible again.
    let controls = app.global::<Controls>();
    if controls.get_capturing_kb() == FORCE_STOP_ACTION {
        controls.set_capturing_kb("".into());
    }
    if let Err(error) = result {
        crate::hotkey::report_error(app, error);
        return;
    }
    save();
    set_force_stop_display(app, combo);
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    install_with_hid(app, st, true);
}

pub(crate) fn install_with_hid(app: &AppWindow, st: &State, start_hid: bool) {
    let State { cfg, gp_shared, .. } = st;
    // The controller (profile id) whose accept started the controller bind
    // waiting now; "" when it came from the mouse or keyboard.
    let capture_from: Rc<RefCell<String>> = Rc::default();
    // A key that started a capture, or was just captured: its typematic
    // repeats are neither the bind nor the action it now has, until it's let go.
    let key_guard: Rc<RefCell<Option<String>>> = Rc::default();

    {
        // Nav keys autorepeat on our own timer instead of relying on OS typematic:
        // injected key events (Steam Input's desktop mode maps the pad's dpad to
        // arrow keys) send a single down/up pair with no repeats, so a held dpad
        // would otherwise move one step. Cadence mirrors the pad autorepeat.
        let held: Rc<RefCell<Option<String>>> = Rc::new(RefCell::new(None));
        let timer = Rc::new(slint::Timer::default());
        {
            let app_weak = app.as_weak();
            let cfg = cfg.clone();
            let held = held.clone();
            let timer = timer.clone();
            let key_guard = key_guard.clone();
            app.on_key_combo(move |text, shift, ctrl, alt| -> bool {
                let Some(app) = app_weak.upgrade() else {
                    return false;
                };
                if app.get_running() {
                    return false;
                }
                // OS typematic repeat of the held nav key — swallow, our timer drives.
                if held.borrow().as_deref() == Some(text.as_str()) {
                    return true;
                }
                // Still held from starting a capture, or from being captured.
                if key_guard.borrow().as_deref() == Some(text.as_str()) {
                    return true;
                }
                let Some(combo) = combo_from_event(&text, shift, ctrl, alt) else {
                    return false;
                };
                let action_name = config::kb_lookup(&cfg.borrow(), &combo);
                let Some(action) = action_name.and_then(gamepad::action_by_name) else {
                    return false;
                };
                let origin = gamepad::Origin::keyboard(config::kb_vertical(&cfg.borrow()));
                note_origin(&app, &origin);
                let was_capturing = capturing(&app);
                apply_action(&app, action, &origin);
                if !was_capturing && capturing(&app) {
                    // This key (accept) started a bind's wait: its repeats
                    // mustn't become the bind.
                    *key_guard.borrow_mut() = Some(text.to_string());
                }
                if key_repeats(action) {
                    *held.borrow_mut() = Some(text.to_string());
                    let app_weak = app_weak.clone();
                    let held = held.clone();
                    let timer_inner = timer.clone();
                    timer.start(
                        slint::TimerMode::SingleShot,
                        std::time::Duration::from_millis(300),
                        move || {
                            let app_weak = app_weak.clone();
                            let held = held.clone();
                            let origin = origin.clone();
                            let timer_weak = Rc::downgrade(&timer_inner);
                            timer_inner.start(
                                slint::TimerMode::Repeated,
                                // Close to keyboard typematic — slow enough to control,
                                // fast enough that the 320ms tile animation reads as a
                                // continuous glide instead of restarting per step.
                                std::time::Duration::from_millis(50),
                                move || {
                                    let Some(app) = app_weak.upgrade() else {
                                        if let Some(t) = timer_weak.upgrade() {
                                            t.stop();
                                        }
                                        return;
                                    };
                                    if app.get_running() || held.borrow().is_none() {
                                        *held.borrow_mut() = None;
                                        if let Some(t) = timer_weak.upgrade() {
                                            t.stop();
                                        }
                                        return;
                                    }
                                    apply_action(&app, action, &origin);
                                },
                            );
                        },
                    );
                } else {
                    *held.borrow_mut() = None;
                    timer.stop();
                }
                true
            });
        }
        {
            let held = held.clone();
            let timer = timer.clone();
            let key_guard = key_guard.clone();
            app.on_key_release(move |text| {
                // "" = focus lost mid-hold: clear unconditionally.
                if text.is_empty() || held.borrow().as_deref() == Some(text.as_str()) {
                    *held.borrow_mut() = None;
                    timer.stop();
                }
                if text.is_empty() || key_guard.borrow().as_deref() == Some(text.as_str()) {
                    *key_guard.borrow_mut() = None;
                }
            });
        }
    }

    {
        // A key, click or tap while attract mode shows (or the library is
        // still fading back in): it only wakes the library. A key's own
        // repeats are swallowed until it is let go, so holding the key that
        // woke it can't go on to step or launch.
        let app_weak = app.as_weak();
        let key_guard = key_guard.clone();
        app.global::<Attract>().on_wake(move |text| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            crate::attract::intercept(&app);
            if !text.is_empty() {
                *key_guard.borrow_mut() = Some(text.to_string());
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Hints>().on_refresh(move || {
            if let Some(app) = app_weak.upgrade() {
                refresh_hints(&app, &cfg.borrow());
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let key_guard = key_guard.clone();
        app.global::<Controls>()
            .on_kb_capture(move |text, shift, ctrl, alt| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                // The repeat of the key that started this wait, not a new press.
                if key_guard.borrow().as_deref() == Some(text.as_str()) {
                    return;
                }
                // Its own repeats from here on aren't its new action either.
                *key_guard.borrow_mut() = Some(text.to_string());
                let Some(combo) = combo_from_event(&text, shift, ctrl, alt) else {
                    return;
                };
                let action = app.global::<Controls>().get_capturing_kb().to_string();
                if action.is_empty() {
                    return;
                }
                if action == FORCE_STOP_ACTION {
                    if !crate::hotkey::is_supported(&combo) {
                        toast(&app, ToastKind::Error, "Use a modifier + key, or any F-key");
                        return;
                    }
                    edit_force_stop(&app, &cfg, &combo);
                    return;
                }
                {
                    let mut c = cfg.borrow_mut();
                    config::set_kb_binding(&mut c, &action, &combo);
                    finish_save(Some(&app), "settings", c.queue_settings());
                }
                app.global::<Controls>().set_capturing_kb("".into());
                refresh_kb_models(&app, &cfg.borrow());
            });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Controls>().on_clear_kb(move |action| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if action == FORCE_STOP_ACTION {
                edit_force_stop(&app, &cfg, "");
                return;
            }
            if app.global::<Controls>().get_capturing_kb() == action {
                app.global::<Controls>().set_capturing_kb("".into());
            }
            {
                let mut c = cfg.borrow_mut();
                config::set_kb_binding(&mut c, action.as_str(), "");
                finish_save(Some(&app), "settings", c.queue_settings());
            }
            refresh_kb_models(&app, &cfg.borrow());
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let gp_shared = gp_shared.clone();
        let capture_from = capture_from.clone();
        // Rebuilding the live-device VecModels every 80 ms tick churns allocations while
        // nothing moves. Diff against the last published state and only rebuild on change.
        let last_devices: RefCell<Vec<gamepad::Device>> = RefCell::new(Vec::new());
        let last_pads: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let last_connected: RefCell<Option<Vec<bool>>> = RefCell::new(None);
        app.global::<Controls>().on_poll_gamepad(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            // Tell the input thread the controls panel is live so it keeps publishing the
            // device snapshot; when this stops firing (panel closed) publishing idles off.
            // One lock for the stamp, the capture hand-off, and the snapshot.
            let (captured, devices) = {
                let mut s = gp_shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.poll_at_ms = gamepad::mono_ms();
                (s.captured.take(), s.devices.clone())
            };
            if let Some(input) = captured {
                let id = app.global::<Controls>().get_pad_capturing_id().to_string();
                let action = app
                    .global::<Controls>()
                    .get_pad_capturing_action()
                    .to_string();
                let from = std::mem::take(&mut *capture_from.borrow_mut());
                app.global::<Controls>().set_pad_capturing_id("".into());
                app.global::<Controls>().set_pad_capturing_action("".into());
                if !id.is_empty() && !action.is_empty() {
                    pad_bind_guarded(&app, &cfg, &gp_shared, &id, &action, &input, &from);
                }
            }
            let c = cfg.borrow();
            // Pad set matters too: LiveDevice.added and pad_connected read the config,
            // so an added/removed pad must refresh even when device state is static.
            let pads: Vec<String> = config::pad_list(&c).iter().map(|p| p.id.clone()).collect();
            let pads_changed = *last_pads.borrow() != pads;
            if pads_changed || *last_devices.borrow() != devices {
                let live: Vec<LiveDevice> = devices
                    .iter()
                    .map(|d| LiveDevice {
                        id: d.id.as_str().into(),
                        name: d.name.as_str().into(),
                        buttons: ModelRc::from(Rc::new(VecModel::from(d.buttons.clone()))),
                        axes: ModelRc::from(Rc::new(VecModel::from(
                            d.axes.iter().map(|a| *a as f32).collect::<Vec<f32>>(),
                        ))),
                        added: config::pad_exists(&c, &d.id),
                    })
                    .collect();
                app.global::<Controls>()
                    .set_live_devices(ModelRc::from(Rc::new(VecModel::from(live))));
                *last_devices.borrow_mut() = devices.clone();
            }
            let connected: Vec<bool> = pads
                .iter()
                .map(|id| devices.iter().any(|d| &d.id == id))
                .collect();
            if last_connected.borrow().as_ref() != Some(&connected) {
                app.global::<Controls>()
                    .set_pad_connected(ModelRc::from(Rc::new(VecModel::from(connected.clone()))));
                *last_connected.borrow_mut() = Some(connected);
            }
            if pads_changed {
                *last_pads.borrow_mut() = pads;
            }
        });
    }

    {
        // Wait for the next press on controller `id` as the new input for
        // `action`. The input thread stops navigating with that controller
        // meanwhile (a button held as the wait begins doesn't count), and
        // re-primes it after, so the press never also does its old (or new)
        // action. The others stay live, and their Back cancels.
        let app_weak = app.as_weak();
        let gp_shared = gp_shared.clone();
        let capture_from = capture_from.clone();
        app.global::<Controls>()
            .on_pad_capture(move |id, action, from| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let c = app.global::<Controls>();
                c.set_capturing_kb("".into());
                c.set_pad_capturing_id(id.clone());
                c.set_pad_capturing_action(action);
                *capture_from.borrow_mut() = from.to_string();
                let mut s = gp_shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.captured = None;
                s.capture = Some(id.to_string());
            });
    }
    {
        let app_weak = app.as_weak();
        let gp_shared = gp_shared.clone();
        let capture_from = capture_from.clone();
        app.global::<Controls>().on_cancel_capture(move || {
            capture_from.borrow_mut().clear();
            if let Some(app) = app_weak.upgrade() {
                let c = app.global::<Controls>();
                c.set_capturing_kb("".into());
                c.set_pad_capturing_id("".into());
                c.set_pad_capturing_action("".into());
            }
            let mut s = gp_shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if s.capture.is_some() || s.captured.is_some() {
                s.capture = None;
                s.captured = None;
                s.reprime = true;
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let gp_shared = gp_shared.clone();
        app.global::<Controls>()
            .on_pad_clear(move |id, action, from| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let c = app.global::<Controls>();
                if c.get_pad_capturing_id() == id && c.get_pad_capturing_action() == action {
                    c.invoke_cancel_capture();
                }
                pad_bind_guarded(&app, &cfg, &gp_shared, &id, &action, "", &from);
            });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let gp_shared = gp_shared.clone();
        app.global::<Controls>()
            .on_pad_set_relative(move |id, val| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                apply_pad_change(&app, &cfg, &gp_shared, |c| {
                    config::set_pad_relative(c, id.as_str(), val)
                });
            });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let gp_shared = gp_shared.clone();
        app.global::<Controls>().on_pad_remove(move |id, from| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            // A controller removing its own profile would leave it nothing to
            // navigate with (the panel refuses this too; see panel_nav.rs).
            if !from.is_empty() && from == id {
                return;
            }
            if app.global::<Controls>().get_pad_capturing_id() == id {
                app.global::<Controls>().invoke_cancel_capture();
            }
            apply_pad_change(&app, &cfg, &gp_shared, |c| {
                config::remove_pad(c, id.as_str())
            });
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        let gp_shared = gp_shared.clone();
        app.global::<Controls>().on_pad_add(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let devices = gp_shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .devices
                .clone();
            let new = {
                let c = cfg.borrow();
                devices
                    .iter()
                    .find(|d| !config::pad_exists(&c, &d.id))
                    .cloned()
            };
            if let Some(d) = new {
                apply_pad_change(&app, &cfg, &gp_shared, |c| {
                    config::add_pad(c, &d.id, &d.name)
                });
                app.global::<Controls>()
                    .set_expanded_pad_id(d.id.as_str().into());
            } else if devices.is_empty() {
                toast(
                    &app,
                    ToastKind::Info,
                    "No controller detected — plug one in first",
                );
            } else {
                toast(
                    &app,
                    ToastKind::Info,
                    "All connected controllers are already added",
                );
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Controls>().on_pad_rename(move |id, name| {
            let r = mutate_settings(&cfg, |c| {
                config::set_pad_name(c, id.as_str(), name.as_str())
            });
            if let Some(app) = app_weak.upgrade() {
                finish_save(Some(&app), "settings", r);
            } else {
                config::report_save("settings", r);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Controls>()
            .on_device_toast(move |id, fallback, verb, kind| {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let display = config::pad_name(&cfg.borrow(), id.as_str())
                    .unwrap_or_else(|| fallback.to_string());
                toast(&app, kind, format!("{display} {verb}"));
            });
    }

    if start_hid {
        let app_weak = app.as_weak();
        let dev_weak = app.as_weak();
        let gp_shared = gp_shared.clone();
        let pid_state = st.pid_state.clone();
        gamepad::start(
            gp_shared,
            // A game has the screen. Checked once per input-thread wake.
            move || {
                pid_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_some()
                    && !crate::launcher_is_foreground()
            },
            move |action, origin| {
                if !crate::launcher_is_foreground() {
                    return;
                }
                let app_weak = app_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(app) = app_weak.upgrade() {
                        // Pad input doesn't count as input to Windows, so the
                        // display would time out under someone using only a
                        // pad. Not while a game runs: it owns that then.
                        if !app.get_running() {
                            crate::attract::keep_display_awake();
                        }
                        note_origin(&app, &origin);
                        apply_action(&app, action, &origin);
                    }
                });
            },
            move |evt| {
                let dev_weak = dev_weak.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(app) = dev_weak.upgrade() else {
                        return;
                    };
                    use gamepad::DeviceEvent::*;
                    let (id, name, verb, kind) = match evt {
                        Connected { id, name } => {
                            // A controller with no profile yet: offer to bind it.
                            app.global::<QuickBind>()
                                .invoke_check(id.as_str().into(), name.as_str().into());
                            (id, name, "connected", ToastKind::Success)
                        }
                        Disconnected { id, name } => (id, name, "disconnected", ToastKind::Info),
                    };
                    app.global::<Controls>().invoke_device_toast(
                        id.into(),
                        name.into(),
                        verb.into(),
                        kind,
                    );
                });
            },
        );
    }
}

/// Deliver a gamepad/keyboard action directly into the live UI wiring
/// (used by end-to-end tests to simulate controller input without physical HID).
pub fn dispatch_action(app: &AppWindow, action: gamepad::Action, origin: &gamepad::Origin) {
    note_origin(app, origin);
    apply_action(app, action, origin);
}

/// Actions that keep firing while their key is held.
fn key_repeats(a: gamepad::Action) -> bool {
    use gamepad::Action::*;
    matches!(
        a,
        NavLeft | NavRight | NavUp | NavDown | PageLeft | PageRight
    )
}

/// A bind is waiting for its new input (keyboard or controller).
fn capturing(app: &AppWindow) -> bool {
    let c = app.global::<Controls>();
    !c.get_capturing_kb().is_empty() || !c.get_pad_capturing_action().is_empty()
}

/// "Browse left and Launch / select".
fn action_labels(ids: &[&str]) -> String {
    ids.iter()
        .map(|id| {
            config::ACTIONS
                .iter()
                .find(|a| a.id == *id)
                .map_or(*id, |a| a.label)
        })
        .collect::<Vec<_>>()
        .join(" and ")
}

/// Bind `input` to `action` on controller `id` ("" clears it), asked for by
/// controller `from` ("" for the mouse or keyboard). A change that would
/// leave the controller without one of its essential binds (browse
/// left/right, launch, back: see `config::pad_bind_loses`) is refused when
/// that controller asked for it itself, since it couldn't then undo it; from
/// anywhere else it goes ahead, with a warning.
fn pad_bind_guarded(
    app: &AppWindow,
    cfg: &Rc<RefCell<Config>>,
    gp_shared: &Arc<Mutex<gamepad::Shared>>,
    id: &str,
    action: &str,
    input: &str,
    from: &str,
) {
    let (lost, name) = {
        let c = cfg.borrow();
        (
            config::pad_bind_loses(&c, id, action, input),
            config::pad_name(&c, id).unwrap_or_else(|| "This controller".to_string()),
        )
    };
    if !lost.is_empty() && from == id {
        toast(
            app,
            ToastKind::Error,
            format!(
                "Kept binding: {name} needs {}. Use another button, or \
                 edit via keyboard or mouse",
                action_labels(&lost)
            ),
        );
        return;
    }
    finish_save(
        Some(app),
        "settings",
        mutate_settings(cfg, |c| config::set_pad_binding(c, id, action, input)),
    );
    rebuild_pad_profiles(app, &cfg.borrow(), gp_shared);
    if !lost.is_empty() {
        toast(
            app,
            ToastKind::Info,
            format!("{name}: {} is now unbound", action_labels(&lost)),
        );
    }
}

fn apply_pad_change(
    app: &AppWindow,
    cfg: &Rc<RefCell<Config>>,
    gp_shared: &Arc<Mutex<gamepad::Shared>>,
    f: impl FnOnce(&mut Config),
) {
    persist_settings(Some(app), cfg, f);
    rebuild_pad_profiles(app, &cfg.borrow(), gp_shared);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_force_stop_edit_keeps_display_and_skips_save() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        crate::ui_model::audio::set_headless(&app);
        let controls = app.global::<Controls>();
        set_force_stop_display(&app, "Ctrl+F9");
        controls.set_capturing_kb(FORCE_STOP_ACTION.into());
        finish_force_stop_edit(&app, "Alt+Q", Err("Already in use".into()), || {
            panic!("queued a rejected edit")
        });
        assert!(controls.get_capturing_kb().is_empty());
        assert_eq!(controls.get_force_stop_hotkey(), "Ctrl + F9");
        let toast = app.global::<crate::Toast>();
        assert_eq!(toast.get_kind(), ToastKind::Error);
        assert_eq!(toast.get_msg(), "Already in use");
    }

    #[test]
    fn headless_force_stop_edits_and_clear_commit_without_a_window() {
        i_slint_backend_testing::init_no_event_loop();
        let app = AppWindow::new().unwrap();
        crate::ui_model::audio::set_headless(&app);
        let mut saved = Vec::new();
        for (combo, display) in [("Alt+Q", "Alt + Q"), ("", "Disabled")] {
            let result = crate::hotkey::apply(&app, combo);
            finish_force_stop_edit(&app, combo, result, || saved.push(combo));
            assert_eq!(app.global::<Controls>().get_force_stop_hotkey(), display);
        }
        assert_eq!(saved, ["Alt+Q", ""]);
    }
}
