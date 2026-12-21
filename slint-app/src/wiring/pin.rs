use super::persist::persist_settings;
use crate::config::Config;
use crate::pin::{self, lock_message, Lockout, UNLOCK_CHOICES as CORE_UNLOCK_CHOICES};
use crate::state::State;
use crate::ui_model::toast;
use crate::{
    AppWindow, GuardedAction, Kiosk, ScanState, Selection, Spice2tuxState, SteamState, ToastKind,
};
use slint::{ComponentHandle, SharedString};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

thread_local! {
    static ENTRY: RefCell<String> = const { RefCell::new(String::new()) };
    // Deadline until which gated actions are allowed without re-entering the PIN.
    static UNLOCK_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
    // Wrong PINs in a row, and the entry lockout they earned.
    static LOCKOUT: Cell<Lockout> = const { Cell::new(Lockout::new()) };
    // Counts the lockout down on the PIN pad's error line.
    static LOCK_TICK: slint::Timer = slint::Timer::default();
}

/// Seconds left on the lockout, 0 when entry is open.
fn locked_secs() -> u64 {
    LOCKOUT.with(|l| l.get().remaining(Instant::now()))
}

/// Show the lockout on the PIN pad and count it down; clears the line when it
/// runs out. No-op when entry isn't locked.
fn show_lockout(app: &AppWindow) {
    let secs = locked_secs();
    if secs == 0 {
        return;
    }
    app.global::<Kiosk>()
        .set_pad_error(lock_message(secs).into());
    let app_weak = app.as_weak();
    LOCK_TICK.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            move || {
                let Some(app) = app_weak.upgrade() else {
                    return;
                };
                let secs = locked_secs();
                let msg = if secs == 0 {
                    SharedString::default()
                } else {
                    lock_message(secs).into()
                };
                app.global::<Kiosk>().set_pad_error(msg);
                if secs == 0 {
                    LOCK_TICK.with(slint::Timer::stop);
                }
            },
        );
    });
}

/// The "Stay unlocked" choices: grace seconds and label. 0 = ask for the PIN
/// on every action; u32::MAX = stay unlocked until the app closes.
pub(crate) const UNLOCK_CHOICES: &[(u32, &str)] = CORE_UNLOCK_CHOICES;

fn index_to_secs(i: i32) -> u32 {
    usize::try_from(i)
        .ok()
        .and_then(|i| UNLOCK_CHOICES.get(i))
        .map_or(0, |&(secs, _)| secs)
}

/// A value that isn't one of the choices (hand-edited settings.json) shows as
/// the last one, the longest grace.
pub(crate) fn secs_to_index(s: u32) -> i32 {
    UNLOCK_CHOICES
        .iter()
        .position(|&(secs, _)| secs == s)
        .unwrap_or(UNLOCK_CHOICES.len() - 1) as i32
}

fn unlocked() -> bool {
    UNLOCK_UNTIL.with(|u| u.get().is_some_and(|deadline| Instant::now() < deadline))
}

/// Perform a gated action once the PIN gate has cleared (or is disabled).
pub(crate) fn dispatch(app: &AppWindow, action: GuardedAction) {
    match action {
        GuardedAction::Settings => {
            app.set_settings_open(true);
            app.set_controls_open(false);
            app.set_stats_open(false);
        }
        GuardedAction::Controls => {
            app.set_controls_open(true);
            app.set_settings_open(false);
            app.set_stats_open(false);
        }
        GuardedAction::Edit => app.invoke_game_edit(),
        GuardedAction::Add => app.invoke_game_add(),
        GuardedAction::AddServer => app.global::<crate::Servers>().invoke_add(),
        GuardedAction::Remove => app.global::<Selection>().invoke_request_remove(),
        // The other two library-mutating entry points on the add screen / welcome hub.
        GuardedAction::Scan => app.global::<ScanState>().invoke_pick_root(),
        GuardedAction::SteamImport => app.global::<SteamState>().invoke_open_scan(),
        GuardedAction::Spice2tuxImport => app.global::<Spice2tuxState>().invoke_open_import(),
        GuardedAction::Quit => app.invoke_quit(),
        // Explorer, spice2x's own config UI and windowed mode all leave (or
        // expose a way out of) the kiosk.
        GuardedAction::Folder => app.invoke_game_folder(),
        GuardedAction::Config => app.invoke_game_config(),
        GuardedAction::Fullscreen => app.invoke_toggle_fullscreen(),
    }
}

fn try_submit(app: &AppWindow, cfg: &Rc<RefCell<Config>>) {
    let entry = ENTRY.with(|e| e.borrow().clone());
    if locked_secs() > 0 {
        ENTRY.with(|e| e.borrow_mut().clear());
        app.global::<Kiosk>().set_entry_len(0);
        show_lockout(app);
        return;
    }
    if entry.chars().count() < 4 {
        return;
    }
    let grace = cfg.borrow().settings.kiosk_unlock_secs;
    let ok = pin::verify(&cfg.borrow().settings.kiosk_pin, &entry);
    ENTRY.with(|e| e.borrow_mut().clear());
    app.global::<Kiosk>().set_entry_len(0);
    LOCKOUT.with(|l| {
        let mut v = l.get();
        if ok {
            v.succeed();
        } else {
            v.fail(Instant::now());
        }
        l.set(v);
    });
    if ok {
        if grace > 0 {
            UNLOCK_UNTIL
                .with(|u| u.set(Instant::now().checked_add(Duration::from_secs(grace as u64))));
        }
        app.set_pin_open(false);
        dispatch(app, app.global::<Kiosk>().get_pending());
    } else if locked_secs() > 0 {
        show_lockout(app);
    } else {
        app.global::<Kiosk>().set_pad_error("Wrong PIN".into());
    }
}

pub(crate) fn install(app: &AppWindow, st: &State) {
    let State { cfg, .. } = st;

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Kiosk>().on_guarded(move |action| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if cfg.borrow().settings.kiosk_pin.is_empty() || unlocked() {
                dispatch(&app, action);
                return;
            }
            ENTRY.with(|e| e.borrow_mut().clear());
            app.global::<Kiosk>().set_entry_len(0);
            app.global::<Kiosk>().set_pad_error("".into());
            app.global::<Kiosk>().set_pending(action);
            app.set_pin_open(true);
            show_lockout(&app);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Kiosk>().on_digit(move |d| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            // Locked out: digits don't register, and the countdown stays up.
            if locked_secs() > 0 {
                show_lockout(&app);
                return;
            }
            let len = ENTRY.with(|e| {
                let mut e = e.borrow_mut();
                if e.chars().count() < 6 {
                    e.push_str(d.as_str());
                }
                e.chars().count()
            });
            app.global::<Kiosk>().set_entry_len(len as i32);
            app.global::<Kiosk>().set_pad_error("".into());
            if len == 6 {
                try_submit(&app, &cfg);
            }
        });
    }

    {
        let app_weak = app.as_weak();
        app.global::<Kiosk>().on_back(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let len = ENTRY.with(|e| {
                let mut e = e.borrow_mut();
                e.pop();
                e.chars().count()
            });
            app.global::<Kiosk>().set_entry_len(len as i32);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Kiosk>().on_ok(move || {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            try_submit(&app, &cfg);
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Kiosk>().on_set_pin(move |current, new| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            // Replacing a PIN takes the current one, as removing it does:
            // someone who finds Settings unlocked mustn't lock the owner out.
            let existing = cfg.borrow().settings.kiosk_pin.clone();
            if !existing.is_empty() && !pin::verify(&existing, current.trim()) {
                app.global::<Kiosk>()
                    .set_settings_error("Wrong current PIN.".into());
                return;
            }
            let new = new.trim().to_string();
            if !pin::valid_pin(&new) {
                app.global::<Kiosk>()
                    .set_settings_error("PIN must be 4–6 digits.".into());
                return;
            }
            persist_settings(Some(&app), &cfg, |c| {
                c.settings.kiosk_pin = pin::make_record(&new)
            });
            UNLOCK_UNTIL.with(|u| u.set(None));
            app.global::<Kiosk>().set_has_pin(true);
            app.global::<Kiosk>().set_settings_error("".into());
            toast(&app, ToastKind::Success, "Kiosk PIN set");
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Kiosk>().on_remove_pin(move |current| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            if cfg.borrow().settings.kiosk_pin.is_empty() {
                return;
            }
            if !pin::verify(&cfg.borrow().settings.kiosk_pin, current.trim()) {
                app.global::<Kiosk>()
                    .set_settings_error("Wrong current PIN.".into());
                return;
            }
            persist_settings(Some(&app), &cfg, |c| c.settings.kiosk_pin.clear());
            UNLOCK_UNTIL.with(|u| u.set(None));
            app.global::<Kiosk>().set_has_pin(false);
            app.global::<Kiosk>().set_settings_error("".into());
            toast(&app, ToastKind::Info, "Kiosk PIN removed");
        });
    }

    {
        let app_weak = app.as_weak();
        let cfg = cfg.clone();
        app.global::<Kiosk>().on_unlock_selected(move |i| {
            let Some(app) = app_weak.upgrade() else {
                return;
            };
            let secs = index_to_secs(i);
            persist_settings(Some(&app), &cfg, |c| c.settings.kiosk_unlock_secs = secs);
            // A tighter window takes effect immediately.
            UNLOCK_UNTIL.with(|u| u.set(None));
            app.global::<Kiosk>().set_unlock_index(secs_to_index(secs));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unlock_choices_round_trip() {
        for (i, &(secs, _)) in UNLOCK_CHOICES.iter().enumerate() {
            assert_eq!(index_to_secs(i as i32), secs);
            assert_eq!(secs_to_index(secs), i as i32);
        }
        assert_eq!(index_to_secs(-1), 0);
        assert_eq!(index_to_secs(99), 0);
        assert_eq!(secs_to_index(123), UNLOCK_CHOICES.len() as i32 - 1);
    }
}
