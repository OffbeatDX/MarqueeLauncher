use crate::{AppWindow, ToastKind};
pub use marquee_core::hotkey_parse::is_supported;

pub(crate) fn report_error(app: &AppWindow, error: String) {
    log::warn!(target: "hotkey", "{error}");
    crate::ui_model::toast(app, ToastKind::Error, error);
}

#[cfg(not(windows))]
pub(crate) fn apply(_app: &AppWindow, _combo: &str) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
pub(crate) fn apply(app: &AppWindow, combo: &str) -> Result<(), String> {
    use slint::ComponentHandle;

    if crate::ui_model::audio::is_headless(app) {
        return Ok(());
    }
    if !app.global::<crate::Controls>().get_elevated() {
        return Err("Run the launcher as administrator to set a force-stop hotkey.".into());
    }
    native::apply(app, combo)
}

#[cfg(windows)]
mod native {
    use super::*;
    use marquee_core::hotkey_parse::parse_hotkey;
    use slint::ComponentHandle;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_HOTKEY, WM_NCDESTROY};

    const SUBCLASS_ID: usize = 0x4D51_4C32;
    const FIRST: i32 = 0xB001;
    const SECOND: i32 = 0xB002;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Binding {
        id: i32,
        keys: (u32, u32),
    }

    struct Handler {
        hwnd: HWND,
        app: slint::Weak<AppWindow>,
        active: Cell<Option<Binding>>,
    }

    // The launcher has one main window. Keep its receiver on the owning UI
    // thread because older common controls do not export GetWindowSubclass.
    thread_local! {
        static HANDLER: RefCell<Option<Rc<Handler>>> = const { RefCell::new(None) };
    }

    fn receiver(hwnd: HWND) -> Option<Rc<Handler>> {
        HANDLER
            .try_with(|h| h.borrow().as_ref().filter(|h| h.hwnd == hwnd).cloned())
            .ok()
            .flatten()
    }

    // Reserve the new keys on the spare ID while the old keys still work.
    // Comparing parsed keys also makes reloading an alias a no-op.
    fn replace(
        active: &Cell<Option<Binding>>,
        combo: &str,
        register: impl FnOnce(Binding) -> Result<(), String>,
        mut unregister: impl FnMut(i32) -> Result<(), String>,
    ) -> Result<(), String> {
        let old = active.get();
        if combo.trim().is_empty() {
            if let Some(old) = old {
                unregister(old.id)?;
                active.set(None);
            }
            return Ok(());
        }
        let keys = parse_hotkey(combo).ok_or_else(|| {
            format!("Invalid force-stop hotkey “{combo}”. Use a modifier + key or an F-key.")
        })?;
        if old.is_some_and(|b| b.keys == keys) {
            return Ok(());
        }
        let id = if old.is_some_and(|b| b.id == FIRST) {
            SECOND
        } else {
            FIRST
        };
        let next = Binding { id, keys };
        register(next)?;
        if let Some(old) = old {
            if let Err(error) = unregister(old.id) {
                if let Err(rollback) = unregister(id) {
                    return Err(format!(
                        "{error} Could not release {combo} either. {rollback}"
                    ));
                }
                return Err(error);
            }
        }
        active.set(Some(next));
        Ok(())
    }

    pub(super) fn apply(app: &AppWindow, combo: &str) -> Result<(), String> {
        let hwnd = crate::touchbridge::find_window(crate::touchbridge::MAIN_WINDOW_TITLE);
        if hwnd.is_null() {
            return Err("Cannot set the force-stop hotkey. Launcher window unavailable.".into());
        }
        // Install the receiver before reserving any keys. Its state belongs to
        // this HWND, so a failed startup can be retried even with the same combo.
        let handler = if let Some(handler) = receiver(hwnd) {
            handler
        } else {
            if combo.trim().is_empty() {
                return Ok(());
            }
            // SAFETY: find_window enumerates this thread's windows.
            if unsafe { SetWindowSubclass(hwnd, Some(hotkey_proc), SUBCLASS_ID, 0) } == 0 {
                return Err("Cannot install the force-stop hotkey handler.".into());
            }
            let handler = Rc::new(Handler {
                hwnd,
                app: app.as_weak(),
                active: Cell::new(None),
            });
            HANDLER.with(|slot| slot.replace(Some(handler.clone())));
            handler
        };
        replace(
            &handler.active,
            combo,
            |binding| {
                let (mods, vk) = binding.keys;
                // SAFETY: plain values and the UI thread's own window.
                if unsafe { RegisterHotKey(hwnd, binding.id, mods, vk) } == 0 {
                    let error = std::io::Error::last_os_error();
                    return Err(format!(
                        "Windows rejected force-stop hotkey {combo}. {error}"
                    ));
                }
                Ok(())
            },
            |id| {
                // SAFETY: this window owns the registration with this ID.
                if unsafe { UnregisterHotKey(hwnd, id) } == 0 {
                    let error = std::io::Error::last_os_error();
                    return Err(format!("Cannot release the force-stop hotkey. {error}"));
                }
                Ok(())
            },
        )?;
        log::info!(target: "hotkey", "force-stop hotkey set to \"{combo}\"");
        Ok(())
    }

    unsafe extern "system" fn hotkey_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        id: usize,
        _refdata: usize,
    ) -> LRESULT {
        if msg == WM_HOTKEY {
            let Some(handler) = receiver(hwnd) else {
                return DefSubclassProc(hwnd, msg, wparam, lparam);
            };
            if handler
                .active
                .get()
                .is_some_and(|b| b.id as usize == wparam)
            {
                if let Some(app) = handler.app.upgrade() {
                    log::info!(target: "hotkey", "pressed → stop");
                    app.invoke_stop();
                }
                return 0;
            }
        }
        if msg == WM_NCDESTROY {
            RemoveWindowSubclass(hwnd, Some(hotkey_proc), id);
            if let Some(handler) = receiver(hwnd) {
                HANDLER.with(|slot| slot.take());
                if let Some(binding) = handler.active.get() {
                    UnregisterHotKey(hwnd, binding.id);
                }
            }
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn bound() -> Binding {
            Binding {
                id: FIRST,
                keys: parse_hotkey("Ctrl+F9").unwrap(),
            }
        }

        #[test]
        fn rejected_or_invalid_hotkey_never_releases_the_old_keys() {
            let active = Cell::new(Some(bound()));
            let error = replace(
                &active,
                "Alt+Q",
                |candidate| {
                    assert_eq!(candidate.id, SECOND);
                    Err("in use".into())
                },
                |_| panic!("released a working hotkey"),
            );
            assert_eq!(error, Err("in use".into()));
            assert!(replace(&active, "Ctrl+Nope", |_| panic!(), |_| panic!()).is_err());
            replace(&active, "control + f9", |_| panic!(), |_| panic!()).unwrap();
            assert_eq!(active.get(), Some(bound()));
        }

        #[test]
        fn failed_startup_can_retry_then_replace_and_clear() {
            let active = Cell::new(None);
            assert!(replace(&active, "Ctrl+F9", |_| Err("busy".into()), |_| panic!()).is_err());
            assert_eq!(active.get(), None);
            replace(&active, "Ctrl+F9", |_| Ok(()), |_| panic!()).unwrap();
            assert_eq!(active.get(), Some(bound()));

            let reserved = Cell::new(false);
            replace(
                &active,
                "F7",
                |candidate| {
                    assert_eq!(candidate.id, SECOND);
                    reserved.set(true);
                    Ok(())
                },
                |id| {
                    assert!(reserved.get());
                    assert_eq!(id, FIRST);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(active.get().unwrap().id, SECOND);
            replace(
                &active,
                "",
                |_| panic!(),
                |id| {
                    assert_eq!(id, SECOND);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(active.get(), None);
            replace(&active, "", |_| panic!(), |_| panic!()).unwrap();
        }

        #[test]
        fn failed_release_rolls_back_the_candidate_and_refuses_a_clear() {
            let active = Cell::new(Some(bound()));
            let mut releases = Vec::new();
            let result = replace(
                &active,
                "F8",
                |_| Ok(()),
                |id| {
                    releases.push(id);
                    if id == FIRST {
                        Err("busy".into())
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(result.is_err());
            assert_eq!(releases, [FIRST, SECOND]);
            assert_eq!(active.get(), Some(bound()));
            assert!(replace(&active, "", |_| panic!(), |_| Err("busy".into())).is_err());
            assert_eq!(active.get(), Some(bound()));
        }
    }
}
