#[cfg(not(windows))]
pub fn tap(_vk: u32) {}

#[cfg(not(windows))]
pub fn tap_with_mods(_vk: u32, _ctrl: bool, _alt: bool, _shift: bool) {}

#[cfg(windows)]
const VK_SHIFT: u32 = 0x10;
#[cfg(windows)]
const VK_CONTROL: u32 = 0x11;
#[cfg(windows)]
const VK_MENU: u32 = 0x12;

/// Both `tap` fns must be called on the Slint event-loop thread: the key-up is
/// delivered via a `slint::Timer` instead of spawning a 60 ms throwaway thread
/// per keystroke. All current callers are UI callbacks.
#[cfg(windows)]
pub fn tap_with_mods(vk: u32, ctrl: bool, alt: bool, shift: bool) {
    if !ctrl && !alt && !shift {
        tap(vk);
        return;
    }
    let mut down = Vec::with_capacity(4);
    if shift {
        down.push(make_input(VK_SHIFT, false));
    }
    if ctrl {
        down.push(make_input(VK_CONTROL, false));
    }
    if alt {
        down.push(make_input(VK_MENU, false));
    }
    down.push(make_input(vk, false));
    send_batch(&down);

    slint::Timer::single_shot(std::time::Duration::from_millis(HOLD_MS), move || {
        let mut up = Vec::with_capacity(4);
        up.push(make_input(vk, true));
        if alt {
            up.push(make_input(VK_MENU, true));
        }
        if ctrl {
            up.push(make_input(VK_CONTROL, true));
        }
        if shift {
            up.push(make_input(VK_SHIFT, true));
        }
        send_batch(&up);
    });
}

#[cfg(windows)]
const HOLD_MS: u64 = 60;

#[cfg(windows)]
pub fn tap(vk: u32) {
    send_batch(&[make_input(vk, false)]);
    slint::Timer::single_shot(std::time::Duration::from_millis(HOLD_MS), move || {
        send_batch(&[make_input(vk, true)]);
    });
}

#[cfg(windows)]
fn make_input(vk: u32, keyup: bool) -> windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        MapVirtualKeyW, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC,
    };
    // SAFETY: A plain-value call with no pointer arguments.
    let scancode = unsafe { MapVirtualKeyW(vk, MAPVK_VK_TO_VSC) } as u16;
    let mut flags = if is_extended(vk) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        0
    };
    if keyup {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk as u16,
                wScan: scancode,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

#[cfg(windows)]
fn send_batch(inputs: &[windows_sys::Win32::UI::Input::KeyboardAndMouse::INPUT]) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SendInput, INPUT};
    if inputs.is_empty() {
        return;
    }
    // SAFETY: `inputs` is a valid non-empty slice of initialized `INPUT` structs.
    unsafe {
        SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

#[cfg(windows)]
fn is_extended(vk: u32) -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        VK_DELETE, VK_DIVIDE, VK_DOWN, VK_END, VK_HOME, VK_INSERT, VK_LEFT, VK_NEXT, VK_PRIOR,
        VK_RIGHT, VK_UP,
    };
    matches!(
        vk as u16,
        VK_DIVIDE
            | VK_INSERT
            | VK_DELETE
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_LEFT
            | VK_RIGHT
            | VK_UP
            | VK_DOWN
    )
}
