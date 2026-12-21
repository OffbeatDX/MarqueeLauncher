//! Dead-key text that Slint's winit backend drops.
//!
//! On a layout with dead keys (US-International, most European layouts) `"`,
//! `'`, `` ` ``, `~` and `^` wait for the next key. winit reports that next key
//! with its plain logical key (Space, or the letter) and puts what the layout
//! actually produced in `text`: `"` for `"`+Space, `"x` for a letter that
//! doesn't combine. Slint 1.18 builds its key event from the logical key, so it
//! types a space or the bare letter and the quote never arrives. Typing a quote
//! into the launch parameters was impossible on such a layout.
//!
//! The window's winit event filter catches those presses and dispatches the
//! produced text instead. Combining presses (`"`+`a` → `ä`) already arrive as
//! that character and pass straight through.
//!
//! The same filter also notes window focus and the last keyboard/mouse/touch
//! input, which Windows asks the system for (`GetForegroundWindow`,
//! `GetLastInputInfo`) and other platforms have no portable call for:
//! [`window_focused`] and the idle timer.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

use slint::platform::WindowEvent;
use slint::winit_030::winit::event::{ElementState, WindowEvent as WinitEvent};
use slint::winit_030::winit::keyboard::{Key, NamedKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};

/// Whether the main window has keyboard focus (winit's `Focused`). Starts
/// true: the window is created in front.
static WINDOW_FOCUSED: AtomicBool = AtomicBool::new(true);
/// [`mono_ms`] at the last keyboard, mouse or touch input to the window.
static LAST_INPUT_MS: AtomicU64 = AtomicU64::new(0);

/// Milliseconds since the first call, monotonic.
fn mono_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// The main window has focus.
#[cfg_attr(windows, allow(dead_code))]
pub fn window_focused() -> bool {
    WINDOW_FOCUSED.load(Ordering::Relaxed)
}

/// Milliseconds since the last keyboard, mouse or touch input to the main
/// window (since [`install`] if there has been none).
#[cfg(test)]
pub fn since_last_input_ms() -> u64 {
    mono_ms().saturating_sub(LAST_INPUT_MS.load(Ordering::Relaxed))
}

fn note_input() {
    LAST_INPUT_MS.store(mono_ms(), Ordering::Relaxed);
    marquee_core::attract::note_window_input();
}

pub fn install(window: &slint::Window) {
    // Start the clock now, so "no input yet" counts from the window's start.
    note_input();
    window.on_winit_window_event(|window, event| {
        match event {
            #[cfg(target_os = "linux")]
            WinitEvent::RedrawRequested if crate::window_mode::linux::defer_first_frame() => {
                return EventResult::PreventDefault;
            }
            WinitEvent::Focused(f) => {
                WINDOW_FOCUSED.store(*f, Ordering::Relaxed);
                #[cfg(target_os = "linux")]
                if *f {
                    crate::wiring::session::main_focused(window);
                }
            }
            WinitEvent::Moved(_) | WinitEvent::Resized(_) => {
                if crate::zoom::mark_dirty() {
                    window.request_redraw();
                }
            }
            WinitEvent::KeyboardInput { .. }
            | WinitEvent::MouseInput { .. }
            | WinitEvent::CursorMoved { .. }
            | WinitEvent::MouseWheel { .. }
            | WinitEvent::Touch(_) => note_input(),
            _ => {}
        }
        let WinitEvent::KeyboardInput {
            event,
            is_synthetic: false,
            ..
        } = event
        else {
            return EventResult::Propagate;
        };
        if event.state != ElementState::Pressed {
            return EventResult::Propagate;
        }
        let key = match &event.logical_key {
            Key::Character(s) => s.as_str(),
            Key::Named(NamedKey::Space) => " ",
            _ => return EventResult::Propagate,
        };
        let Some(text) = produced_text(key, event.text.as_deref()) else {
            return EventResult::Propagate;
        };
        for c in text.chars() {
            let text: slint::SharedString = c.to_string().into();
            window.dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            window.dispatch_event(WindowEvent::KeyReleased { text });
        }
        EventResult::PreventDefault
    });
}

/// The text to type in place of `key` when the layout produced something else
/// for this press. Control characters (Ctrl+letter) stay with Slint's shortcut
/// handling.
fn produced_text<'a>(key: &str, text: Option<&'a str>) -> Option<&'a str> {
    let text = text?;
    if text.is_empty() || text == key || text.chars().any(char::is_control) {
        return None;
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::produced_text;

    #[test]
    fn input_clock_counts_from_the_last_note() {
        super::note_input();
        assert!(super::since_last_input_ms() < 1_000);
    }

    #[test]
    fn dead_key_then_space_types_the_accent() {
        assert_eq!(produced_text(" ", Some("\"")), Some("\""));
        assert_eq!(produced_text(" ", Some("'")), Some("'"));
    }

    #[test]
    fn dead_key_that_does_not_combine_keeps_both() {
        assert_eq!(produced_text("x", Some("\"x")), Some("\"x"));
    }

    #[test]
    fn ordinary_and_control_keys_pass_through() {
        assert_eq!(produced_text("a", Some("a")), None);
        assert_eq!(produced_text("ä", Some("ä")), None);
        assert_eq!(produced_text(" ", Some(" ")), None);
        assert_eq!(produced_text("a", Some("\u{1}")), None);
        assert_eq!(produced_text("a", None), None);
    }
}
