#[cfg(not(target_os = "linux"))]
pub fn available() -> bool {
    cfg!(windows)
}

#[cfg(not(target_os = "linux"))]
pub fn warm() {}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn tap(_vk: u32) {}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn tap_with_mods(_vk: u32, _ctrl: bool, _alt: bool, _shift: bool) {}

#[cfg(target_os = "linux")]
pub use linux::{available, tap, tap_with_mods, warm};

#[cfg(target_os = "linux")]
mod linux {
    use std::env;
    use std::ffi::{c_char, c_int, c_long, c_ulong, CString};
    use std::fs::File;
    use std::io::{self, Write};
    use std::os::fd::AsRawFd;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::OnceLock;
    use std::time::Duration;

    const HOLD_MS: u64 = 60;

    // VK, linux/input-event-codes.h key code, xdotool key name. Device
    // capabilities and both command-line backends use this same mapping.
    const KEYS: &[(u32, u16, &str)] = &[
        (0x08, 14, "BackSpace"),
        (0x0D, 28, "Return"),
        (0x10, 42, "shift"),
        (0x11, 29, "ctrl"),
        (0x12, 56, "alt"),
        (0x20, 57, "space"),
        (0x25, 105, "Left"),
        (0x26, 103, "Up"),
        (0x27, 106, "Right"),
        (0x28, 108, "Down"),
        (0x2E, 111, "Delete"),
        (0x30, 11, "0"),
        (0x31, 2, "1"),
        (0x32, 3, "2"),
        (0x33, 4, "3"),
        (0x34, 5, "4"),
        (0x35, 6, "5"),
        (0x36, 7, "6"),
        (0x37, 8, "7"),
        (0x38, 9, "8"),
        (0x39, 10, "9"),
        (0x41, 30, "a"),
        (0x42, 48, "b"),
        (0x43, 46, "c"),
        (0x44, 32, "d"),
        (0x45, 18, "e"),
        (0x46, 33, "f"),
        (0x47, 34, "g"),
        (0x48, 35, "h"),
        (0x49, 23, "i"),
        (0x4A, 36, "j"),
        (0x4B, 37, "k"),
        (0x4C, 38, "l"),
        (0x4D, 50, "m"),
        (0x4E, 49, "n"),
        (0x4F, 24, "o"),
        (0x50, 25, "p"),
        (0x51, 16, "q"),
        (0x52, 19, "r"),
        (0x53, 31, "s"),
        (0x54, 20, "t"),
        (0x55, 22, "u"),
        (0x56, 47, "v"),
        (0x57, 17, "w"),
        (0x58, 45, "x"),
        (0x59, 21, "y"),
        (0x5A, 44, "z"),
        (0x60, 82, "KP_0"),
        (0x61, 79, "KP_1"),
        (0x62, 80, "KP_2"),
        (0x63, 81, "KP_3"),
        (0x64, 75, "KP_4"),
        (0x65, 76, "KP_5"),
        (0x66, 77, "KP_6"),
        (0x67, 71, "KP_7"),
        (0x68, 72, "KP_8"),
        (0x69, 73, "KP_9"),
        (0xBD, 12, "minus"),
        (0xBE, 52, "period"),
    ];

    type Key = (u16, &'static str);

    fn key(vk: u32) -> Option<Key> {
        let &(_, code, name) = KEYS.iter().find(|&&(v, _, _)| v == vk)?;
        Some((code, name))
    }

    fn chord(vk: u32, ctrl: bool, alt: bool, shift: bool) -> Option<Vec<Key>> {
        let mut keys = Vec::with_capacity(4);
        for (modifier, enabled) in [(0x10, shift), (0x11, ctrl), (0x12, alt)] {
            if enabled && modifier != vk {
                keys.push(key(modifier)?);
            }
        }
        keys.push(key(vk)?);
        Some(keys)
    }

    // Bind the two libc entry points directly. The Slint crate has no libc
    // dependency. glibc's ioctl request is unsigned long, musl's is int.
    #[cfg(not(target_env = "musl"))]
    type Ioctl = c_ulong;
    #[cfg(target_env = "musl")]
    type Ioctl = c_int;

    unsafe extern "C" {
        fn access(path: *const c_char, mode: c_int) -> c_int;
        fn ioctl(fd: c_int, request: Ioctl, ...) -> c_int;
    }

    fn uinput_writable() -> bool {
        const W_OK: c_int = 2;
        // SAFETY: The path is a static, NUL-terminated C string.
        unsafe { access(c"/dev/uinput".as_ptr(), W_OK) == 0 }
    }

    pub fn available() -> bool {
        uinput_writable() || helper().is_some()
    }

    // linux/uinput.h and linux/input.h
    #[repr(C)]
    struct InputId {
        bustype: u16,
        vendor: u16,
        product: u16,
        version: u16,
    }

    #[repr(C)]
    struct UinputSetup {
        id: InputId,
        name: [u8; 80],
        ff_effects_max: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct InputEvent {
        time: [c_long; 2],
        kind: u16,
        code: u16,
        value: i32,
    }

    const _: () = assert!(size_of::<UinputSetup>() == 92);
    const _: () = assert!(size_of::<InputEvent>() == 2 * size_of::<c_long>() + 8);

    const BUS_VIRTUAL: u16 = 0x06;
    const EV_SYN: u16 = 0;
    const EV_KEY: u16 = 1;
    const SYN_REPORT: u16 = 0;
    const UI_DEV_CREATE: Ioctl = 0x5501;
    const UI_DEV_DESTROY: Ioctl = 0x5502;
    const UI_DEV_SETUP: Ioctl = 0x405c_5503;
    const UI_SET_EVBIT: Ioctl = 0x4004_5564;
    const UI_SET_KEYBIT: Ioctl = 0x4004_5565;

    fn checked(result: c_int) -> io::Result<()> {
        if result == -1 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    struct UinputKeyboard(File);

    impl UinputKeyboard {
        fn create() -> io::Result<Self> {
            let file = File::options().write(true).open("/dev/uinput")?;
            let fd = file.as_raw_fd();
            let mut setup = UinputSetup {
                id: InputId {
                    bustype: BUS_VIRTUAL,
                    vendor: 0,
                    product: 0,
                    version: 1,
                },
                name: [0; 80],
                ff_effects_max: 0,
            };
            let name = b"Marquee Launcher Keypad";
            setup.name[..name.len()].copy_from_slice(name);

            // SAFETY: The file owns fd throughout. Both SET requests take a
            // scalar bit number. SETUP reads the initialized repr(C) struct
            // synchronously and CREATE takes no data.
            unsafe {
                for kind in [EV_KEY, EV_SYN] {
                    checked(ioctl(fd, UI_SET_EVBIT, c_ulong::from(kind)))?;
                }
                // Advertise the full first 31 keys so udev identifies a keyboard.
                let mapped = KEYS
                    .iter()
                    .map(|&(_, code, _)| code)
                    .filter(|&code| code > 31);
                for code in (1..=31).chain(mapped) {
                    checked(ioctl(fd, UI_SET_KEYBIT, c_ulong::from(code)))?;
                }
                checked(ioctl(fd, UI_DEV_SETUP, &raw const setup))
                    .map_err(|e| io::Error::other(format!("UI_DEV_SETUP failed: {e}")))?;
                checked(ioctl(fd, UI_DEV_CREATE, 0 as c_ulong))?;
            }
            Ok(Self(file))
        }

        fn send(&self, keys: &[Key], pressed: bool) -> io::Result<()> {
            write_report(&self.0, keys, pressed)
        }
    }

    fn write_report(mut out: impl Write, keys: &[Key], pressed: bool) -> io::Result<()> {
        // Up to three modifiers, the key, then a single SYN_REPORT.
        let mut events = [InputEvent::default(); 5];
        for (event, &(code, _)) in events.iter_mut().zip(keys) {
            event.kind = EV_KEY;
            event.code = code;
            event.value = i32::from(pressed);
        }
        if !pressed {
            events[..keys.len()].reverse();
        }
        events[keys.len()].kind = EV_SYN;
        events[keys.len()].code = SYN_REPORT;
        let report = &events[..=keys.len()];
        // SAFETY: All fields are initialized, the size assertion above
        // excludes padding, and the slice is borrowed only for this write.
        let bytes = unsafe {
            std::slice::from_raw_parts(report.as_ptr().cast::<u8>(), size_of_val(report))
        };
        out.write_all(bytes)
    }

    impl Drop for UinputKeyboard {
        fn drop(&mut self) {
            // SAFETY: This file still owns the uinput fd and DESTROY takes no data.
            unsafe { ioctl(self.0.as_raw_fd(), UI_DEV_DESTROY, 0 as c_ulong) };
        }
    }

    // Keep the device registered across taps. The kernel destroys it when
    // the process closes the fd at exit, even if static destructors don't run.
    static KEYBOARD: OnceLock<Option<UinputKeyboard>> = OnceLock::new();

    fn keyboard() -> Option<&'static UinputKeyboard> {
        if KEYBOARD.get().is_none() && !uinput_writable() {
            return None;
        }
        KEYBOARD
            .get_or_init(|| match UinputKeyboard::create() {
                Ok(device) => Some(device),
                Err(e) => {
                    log::warn!(target: "keypad", "Cannot create uinput keyboard: {e}");
                    None
                }
            })
            .as_ref()
    }

    /// Give the compositor time to discover the keyboard before the first tap.
    pub fn warm() {
        let _ = keyboard();
    }

    pub fn tap(vk: u32) {
        tap_with_mods(vk, false, false, false);
    }

    pub fn tap_with_mods(vk: u32, ctrl: bool, alt: bool, shift: bool) {
        let Some(keys) = chord(vk, ctrl, alt, shift) else {
            return;
        };
        let Some(device) = keyboard() else {
            fallback(&keys);
            return;
        };
        if let Err(e) = device.send(&keys, true) {
            log::warn!(target: "keypad", "uinput press failed: {e}");
            fallback(&keys);
            return;
        }
        slint::Timer::single_shot(Duration::from_millis(HOLD_MS), move || {
            if let Err(e) = device.send(&keys, false) {
                log::warn!(target: "keypad", "uinput release failed: {e}");
            }
        });
    }

    enum Helper {
        Ydotool(PathBuf),
        Xdotool(PathBuf),
    }

    fn executable(name: &str) -> Option<PathBuf> {
        const X_OK: c_int = 1;
        env::split_paths(&env::var_os("PATH")?)
            .map(|dir| dir.join(name))
            .find(|path| {
                path.is_file()
                    && CString::new(path.as_os_str().as_encoded_bytes()).is_ok_and(|s| {
                        // SAFETY: s owns a NUL-terminated path until access returns.
                        unsafe { access(s.as_ptr(), X_OK) == 0 }
                    })
            })
    }

    fn helper() -> Option<Helper> {
        if let Some(path) = executable("ydotool") {
            return Some(Helper::Ydotool(path));
        }
        if env::var_os("DISPLAY").is_some() && env::var_os("WAYLAND_DISPLAY").is_none() {
            return executable("xdotool").map(Helper::Xdotool);
        }
        None
    }

    fn ydotool_args(keys: &[Key]) -> Vec<String> {
        let mut args = vec!["key".into(), "--key-delay".into(), HOLD_MS.to_string()];
        args.extend(keys.iter().map(|(code, _)| format!("{code}:1")));
        args.extend(keys.iter().rev().map(|(code, _)| format!("{code}:0")));
        args
    }

    fn xdotool_key(keys: &[Key]) -> String {
        keys.iter()
            .map(|&(_, name)| name)
            .collect::<Vec<_>>()
            .join("+")
    }

    fn fallback(keys: &[Key]) {
        let Some(helper) = helper() else { return };
        let mut cmd = match helper {
            Helper::Ydotool(path) => {
                let mut cmd = Command::new(path);
                cmd.args(ydotool_args(keys));
                cmd
            }
            Helper::Xdotool(path) => {
                let mut cmd = Command::new(path);
                cmd.args(["key", "--delay", &HOLD_MS.to_string(), &xdotool_key(keys)]);
                cmd
            }
        };
        if env::var_os("APPDIR").is_some() {
            for var in ["APPDIR", "APPIMAGE", "FONTCONFIG_FILE"] {
                cmd.env_remove(var);
            }
        }
        // Spawn and reap the process off the Slint event loop.
        if let Err(e) = std::thread::Builder::new().spawn(move || match cmd.status() {
            Ok(status) if status.success() => {}
            Ok(status) => log::warn!(target: "keypad", "Key helper exited with {status}"),
            Err(e) => log::warn!(target: "keypad", "Cannot run key helper: {e}"),
        }) {
            log::warn!(target: "keypad", "Cannot start key helper thread: {e}");
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::collections::HashSet;

        #[test]
        fn every_marquee_key_maps_to_one_distinct_evdev_code() {
            // Check the physical rows in input-event-codes.h independently of
            // the VK-sorted table, including both keypad digit modes.
            let mut expected = vec![
                (0x08, 14),
                (0x0D, 28),
                (0x10, 42),
                (0x11, 29),
                (0x12, 56),
                (0x20, 57),
                (0x25, 105),
                (0x26, 103),
                (0x27, 106),
                (0x28, 108),
                (0x2E, 111),
                (0xBD, 12),
                (0xBE, 52),
            ];
            for (row, first) in [
                ("1234567890", 2),
                ("QWERTYUIOP", 16),
                ("ASDFGHJKL", 30),
                ("ZXCVBNM", 44),
            ] {
                expected.extend(row.bytes().map(u32::from).zip(first..));
            }
            expected.extend((0x60..=0x69).zip([82, 79, 80, 81, 75, 76, 77, 71, 72, 73]));
            assert_eq!(KEYS.len(), expected.len());
            let mut seen = HashSet::new();
            for (vk, code) in expected {
                assert_eq!(key(vk).map(|k| k.0), Some(code), "VK {vk:#x}");
                assert!(seen.insert(code), "duplicate evdev code {code}");
            }
            assert!(chord(0, true, true, true).is_none());
            assert!(key(0xFF).is_none());
        }

        #[test]
        fn xdotool_distinguishes_digits_and_combines_modifiers() {
            for n in 0..=9 {
                assert_eq!(key(0x30 + n).unwrap().1, n.to_string());
                assert_eq!(key(0x60 + n).unwrap().1, format!("KP_{n}"));
            }
            for letter in b'A'..=b'Z' {
                assert_eq!(
                    key(letter.into()).unwrap().1,
                    (letter as char).to_ascii_lowercase().to_string()
                );
            }
            for (vk, name) in [
                (0x08, "BackSpace"),
                (0x0D, "Return"),
                (0x20, "space"),
                (0x25, "Left"),
                (0x26, "Up"),
                (0x27, "Right"),
                (0x28, "Down"),
                (0x2E, "Delete"),
                (0xBD, "minus"),
                (0xBE, "period"),
            ] {
                assert_eq!(key(vk).unwrap().1, name);
            }
            assert_eq!(
                xdotool_key(&chord(0x41, true, false, false).unwrap()),
                "ctrl+a"
            );
            assert_eq!(
                xdotool_key(&chord(0x25, true, true, true).unwrap()),
                "shift+ctrl+alt+Left"
            );
        }

        #[test]
        fn ydotool_releases_in_reverse_order() {
            let keys = chord(0x61, true, true, true).unwrap();
            assert_eq!(
                ydotool_args(&keys),
                [
                    "key",
                    "--key-delay",
                    "60",
                    "42:1",
                    "29:1",
                    "56:1",
                    "79:1",
                    "79:0",
                    "56:0",
                    "29:0",
                    "42:0",
                ]
            );
        }

        #[test]
        fn uinput_reports_end_in_syn_and_reverse_on_release() {
            let keys = chord(0x41, true, false, false).unwrap();
            let mut bytes = Vec::new();
            write_report(&mut bytes, &keys, true).unwrap();
            write_report(&mut bytes, &keys, false).unwrap();

            let mut expected = Vec::new();
            for (kind, code, value) in [
                (1u16, 29u16, 1i32),
                (1, 30, 1),
                (0, 0, 0),
                (1, 30, 0),
                (1, 29, 0),
                (0, 0, 0),
            ] {
                expected.extend([0; 2 * size_of::<c_long>()]);
                expected.extend(kind.to_ne_bytes());
                expected.extend(code.to_ne_bytes());
                expected.extend(value.to_ne_bytes());
            }
            assert_eq!(bytes, expected);
        }

        #[test]
        #[ignore = "requires writable /dev/uinput, creates a keyboard without sending input"]
        fn warm_reuses_the_registered_keyboard() {
            use crate::keypad;
            assert!(keypad::available());
            keypad::warm();
            let device = KEYBOARD
                .get()
                .and_then(Option::as_ref)
                .expect("uinput keyboard");
            keypad::warm();
            assert!(std::ptr::eq(device, keyboard().unwrap()));
        }
    }
}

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
