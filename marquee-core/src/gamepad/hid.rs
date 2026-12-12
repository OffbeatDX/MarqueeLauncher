use crate::gamepad::{friendly, DeviceEvent};
use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HidD_GetProductString, HidP_GetButtonCaps, HidP_GetCaps, HidP_GetUsageValue, HidP_GetUsages,
    HidP_GetValueCaps, HidP_Input, HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS,
    HIDP_VALUE_CAPS,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, INVALID_HANDLE_VALUE, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::{
    GetRawInputData, GetRawInputDeviceInfoW, GetRawInputDeviceList, RegisterRawInputDevices,
    HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTDEVICELIST, RAWINPUTHEADER, RIDEV_DEVNOTIFY,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RIDI_DEVICENAME, RIDI_PREPARSEDDATA, RID_INPUT, RIM_TYPEHID,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MsgWaitForMultipleObjects,
    PeekMessageW, RegisterClassW, TranslateMessage, GIDC_ARRIVAL, GIDC_REMOVAL, HWND_MESSAGE, MSG,
    PM_REMOVE, QS_ALLINPUT, WM_INPUT, WM_INPUT_DEVICE_CHANGE, WNDCLASSW,
};

const USAGE_PAGE_GENERIC: u16 = 0x01;
const USAGE_PAGE_BUTTON: u16 = 0x09;
const USAGE_JOYSTICK: u16 = 0x04;
const USAGE_GAMEPAD: u16 = 0x05;
const USAGE_HAT: u16 = 0x39;

struct AxisCap {
    usage: u16,
    link: u16,
    lmin: i32,
    lmax: i32,
    bit_size: u16,
}

struct HatCap {
    link: u16,
    lmin: i32,
    lmax: i32,
    bit_size: u16,
}

pub struct HidDev {
    pub id: String,
    pub name: String,
    pub buttons: Vec<bool>,
    pub axes: Vec<f64>,
    /// Reports parsed so far. The nav side compares it to tell a fresh state
    /// from one left over from before a pause in parsing.
    pub reports: u64,
    preparsed: Vec<u8>,
    /// Scratch for `HidP_GetUsages`, sized once: reports can arrive at 1 kHz.
    usages: Vec<u16>,
    button_map: HashMap<u16, usize>,
    num_buttons: usize,
    axis_caps: Vec<AxisCap>,
    hat_caps: Vec<HatCap>,
}

impl HidDev {
    pub fn open(handle: HANDLE) -> Option<HidDev> {
        let preparsed = device_blob(handle, RIDI_PREPARSEDDATA)?;
        let pre = preparsed.as_ptr() as isize;

        // SAFETY: `HIDP_CAPS` is a plain-old-data C struct; all-zero is valid.
        let mut caps: HIDP_CAPS = unsafe { std::mem::zeroed() };
        // SAFETY: `pre` points into `preparsed` which remains live, and `caps`
        // is a valid mutable stack struct.
        if unsafe { HidP_GetCaps(pre, &mut caps) } != HIDP_STATUS_SUCCESS {
            return None;
        }
        if caps.UsagePage != USAGE_PAGE_GENERIC
            || !(caps.Usage == USAGE_JOYSTICK || caps.Usage == USAGE_GAMEPAD)
        {
            return None;
        }

        let mut button_map: HashMap<u16, usize> = HashMap::new();
        let mut num_buttons = 0usize;
        if caps.NumberInputButtonCaps > 0 {
            let mut bcaps: Vec<HIDP_BUTTON_CAPS> = vec![
                // SAFETY: `HIDP_BUTTON_CAPS` is a POD C union struct.
                unsafe { std::mem::zeroed() };
                caps.NumberInputButtonCaps as usize
            ];
            let mut len = caps.NumberInputButtonCaps;
            // SAFETY: `bcaps` has capacity for `len` entries and `pre` is valid.
            if unsafe { HidP_GetButtonCaps(HidP_Input, bcaps.as_mut_ptr(), &mut len, pre) }
                == HIDP_STATUS_SUCCESS
            {
                for c in &bcaps[..len as usize] {
                    if c.UsagePage != USAGE_PAGE_BUTTON {
                        continue;
                    }
                    if c.IsRange != 0 {
                        // SAFETY: `c.IsRange` is non-zero, so the `Range` union arm is active.
                        let r = unsafe { c.Anonymous.Range };
                        for u in r.UsageMin..=r.UsageMax {
                            if let std::collections::hash_map::Entry::Vacant(e) =
                                button_map.entry(u)
                            {
                                e.insert(num_buttons);
                                num_buttons += 1;
                            }
                        }
                    } else {
                        // SAFETY: `c.IsRange` is false, so `NotRange` is active.
                        let nr = unsafe { c.Anonymous.NotRange };
                        if let std::collections::hash_map::Entry::Vacant(e) =
                            button_map.entry(nr.Usage)
                        {
                            e.insert(num_buttons);
                            num_buttons += 1;
                        }
                    }
                }
            }
        }

        let mut axis_caps: Vec<AxisCap> = Vec::new();
        let mut hat_caps: Vec<HatCap> = Vec::new();
        if caps.NumberInputValueCaps > 0 {
            let mut vcaps: Vec<HIDP_VALUE_CAPS> = vec![
                // SAFETY: `HIDP_VALUE_CAPS` is a POD C union struct.
                unsafe { std::mem::zeroed() };
                caps.NumberInputValueCaps as usize
            ];
            let mut len = caps.NumberInputValueCaps;
            // SAFETY: `vcaps` has capacity for `len` entries and `pre` is valid.
            if unsafe { HidP_GetValueCaps(HidP_Input, vcaps.as_mut_ptr(), &mut len, pre) }
                == HIDP_STATUS_SUCCESS
            {
                for c in &vcaps[..len as usize] {
                    if c.UsagePage != USAGE_PAGE_GENERIC {
                        continue;
                    }
                    let usages: Vec<u16> = if c.IsRange != 0 {
                        // SAFETY: `c.IsRange` is non-zero, so `Range` is active.
                        let r = unsafe { c.Anonymous.Range };
                        (r.UsageMin..=r.UsageMax).collect()
                    } else {
                        // SAFETY: `c.IsRange` is false, so `NotRange` is active.
                        vec![unsafe { c.Anonymous.NotRange }.Usage]
                    };
                    for u in usages {
                        if u == USAGE_HAT {
                            hat_caps.push(HatCap {
                                link: c.LinkCollection,
                                lmin: c.LogicalMin,
                                lmax: c.LogicalMax,
                                bit_size: c.BitSize,
                            });
                        } else if (0x30..=0x38).contains(&u) {
                            axis_caps.push(AxisCap {
                                usage: u,
                                link: c.LinkCollection,
                                lmin: c.LogicalMin,
                                lmax: c.LogicalMax,
                                bit_size: c.BitSize,
                            });
                        }
                    }
                }
            }
        }

        if num_buttons == 0 && axis_caps.is_empty() && hat_caps.is_empty() {
            return None;
        }

        let buttons = vec![false; num_buttons + hat_caps.len() * 4];
        let axes = vec![0.0; axis_caps.len()];
        let id = build_id(handle);
        let name = friendly(&id); // compute once, not every poll tick
        Some(HidDev {
            id,
            name,
            buttons,
            axes,
            reports: 0,
            preparsed,
            usages: vec![0u16; num_buttons.max(1)],
            button_map,
            num_buttons,
            axis_caps,
            hat_caps,
        })
    }

    fn parse_report(&mut self, report: *mut u8, len: u32) {
        let pre = self.preparsed.as_ptr() as isize;
        self.reports = self.reports.wrapping_add(1);

        let usages = &mut self.usages;
        let mut ulen = usages.len() as u32;
        // SAFETY: `usages` has capacity `ulen`, `pre` points to `self.preparsed`,
        // and `report` points to `len` readable bytes from the input buffer.
        let st = unsafe {
            HidP_GetUsages(
                HidP_Input,
                USAGE_PAGE_BUTTON,
                0,
                usages.as_mut_ptr(),
                &mut ulen,
                pre,
                report,
                len,
            )
        };
        if st == HIDP_STATUS_SUCCESS {
            for b in &mut self.buttons[..self.num_buttons] {
                *b = false;
            }
            for &u in &usages[..ulen as usize] {
                if let Some(&idx) = self.button_map.get(&u) {
                    self.buttons[idx] = true;
                }
            }
        }

        for (ai, a) in self.axis_caps.iter().enumerate() {
            let mut val: u32 = 0;
            // SAFETY: `val` is a valid stack `u32`, `pre` is `self.preparsed`,
            // and `report` points to `len` readable bytes.
            let ok = unsafe {
                HidP_GetUsageValue(
                    HidP_Input,
                    USAGE_PAGE_GENERIC,
                    a.link,
                    a.usage,
                    &mut val,
                    pre,
                    report.cast_const(),
                    len,
                )
            } == HIDP_STATUS_SUCCESS;
            if ok {
                self.axes[ai] = normalize(val, a);
            }
        }

        for (hi, h) in self.hat_caps.iter().enumerate() {
            let mut val: u32 = 0;
            // SAFETY: `val` is a valid stack `u32`, `pre` is `self.preparsed`,
            // and `report` points to `len` readable bytes.
            let ok = unsafe {
                HidP_GetUsageValue(
                    HidP_Input,
                    USAGE_PAGE_GENERIC,
                    h.link,
                    USAGE_HAT,
                    &mut val,
                    pre,
                    report.cast_const(),
                    len,
                )
            } == HIDP_STATUS_SUCCESS;
            if !ok {
                continue;
            }
            let (up, right, down, left) = parse_hat(val, h);
            let base = self.num_buttons + hi * 4;
            self.buttons[base] = up;
            self.buttons[base + 1] = right;
            self.buttons[base + 2] = down;
            self.buttons[base + 3] = left;
        }
    }
}

fn parse_hat(val: u32, h: &HatCap) -> (bool, bool, bool, bool) {
    let raw = if h.lmin < 0 {
        i64::from(sign_extend(val, h.bit_size))
    } else {
        i64::from(val)
    };
    let positions = (i64::from(h.lmax) - i64::from(h.lmin) + 1).max(1);
    let v = raw - i64::from(h.lmin);
    if v >= 0 && v < positions {
        let oct = v * 8 / positions;
        (
            oct == 7 || oct == 0 || oct == 1,
            (1..=3).contains(&oct),
            (3..=5).contains(&oct),
            (5..=7).contains(&oct),
        )
    } else {
        (false, false, false, false)
    }
}

fn normalize(raw: u32, a: &AxisCap) -> f64 {
    let v = if a.lmin < 0 {
        sign_extend(raw, a.bit_size) as f64
    } else {
        raw as f64
    };
    let span = (i64::from(a.lmax) - i64::from(a.lmin)) as f64;
    if span > 0.0 {
        (((v - f64::from(a.lmin)) / span) * 2.0 - 1.0).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn sign_extend(raw: u32, bits: u16) -> i32 {
    let bits = bits as u32;
    if bits == 0 || bits >= 32 {
        return raw as i32;
    }
    if raw & (1 << (bits - 1)) != 0 {
        (raw as i64 - (1i64 << bits)) as i32
    } else {
        raw as i32
    }
}

fn device_blob(handle: HANDLE, command: u32) -> Option<Vec<u8>> {
    let mut size: u32 = 0;
    // SAFETY: Querying required byte size by passing null buffer.
    unsafe { GetRawInputDeviceInfoW(handle, command, null_mut(), &mut size) };
    if size == 0 {
        return None;
    }
    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` has `size` writable bytes and `size` holds its capacity.
    let r = unsafe {
        GetRawInputDeviceInfoW(handle, command, buf.as_mut_ptr() as *mut c_void, &mut size)
    };
    if r == u32::MAX {
        None
    } else {
        Some(buf)
    }
}

fn build_id(handle: HANDLE) -> String {
    let mut size: u32 = 0;
    // SAFETY: Querying character count for device name by passing null buffer.
    unsafe { GetRawInputDeviceInfoW(handle, RIDI_DEVICENAME, null_mut(), &mut size) };
    let mut wpath = vec![0u16; size.max(1) as usize + 1];
    let mut got_name = false;
    if size > 0 {
        let mut cap = size;
        // SAFETY: `wpath` has `cap + 1` `u16` elements; `cap` is the queried count.
        let r = unsafe {
            GetRawInputDeviceInfoW(
                handle,
                RIDI_DEVICENAME,
                wpath.as_mut_ptr() as *mut c_void,
                &mut cap,
            )
        };
        if r != u32::MAX && r > 0 {
            let end = (r as usize).min(wpath.len() - 1);
            wpath[end] = 0;
            got_name = true;
        }
    }
    let path = if got_name {
        let nul = wpath.iter().position(|&c| c == 0).unwrap_or(wpath.len());
        String::from_utf16_lossy(&wpath[..nul])
    } else {
        String::new()
    };
    let (vid, pid) = parse_vid_pid(&path);
    let product = if got_name {
        product_string(&wpath)
    } else {
        None
    }
    .unwrap_or_else(|| "Controller".to_string());
    format!("{product} (Vendor: {vid:04x} Product: {pid:04x})")
}

fn parse_vid_pid(path: &str) -> (u16, u16) {
    let up = path.to_ascii_uppercase();
    let grab = |key: &str| -> u16 {
        up.find(key)
            .map(|i| &up[i + key.len()..])
            .map(|s| s.chars().take(4).collect::<String>())
            .and_then(|h| u16::from_str_radix(&h, 16).ok())
            .unwrap_or(0)
    };
    (grab("VID_"), grab("PID_"))
}

fn product_string(wpath: &[u16]) -> Option<String> {
    // SAFETY: `wpath` is guaranteed NUL-terminated by `build_id`.
    let h = unsafe {
        CreateFileW(
            wpath.as_ptr(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null(),
            OPEN_EXISTING,
            0,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut buf = [0u16; 128];
    // SAFETY: `h` is a valid device handle and `buf` is `(buf.len() * 2)` bytes.
    let ok = unsafe {
        HidD_GetProductString(h, buf.as_mut_ptr() as *mut c_void, (buf.len() * 2) as u32)
    };
    // SAFETY: `h` was opened by `CreateFileW` above and is closed once.
    unsafe { CloseHandle(h) };
    if ok == 0 {
        return None;
    }
    let s = String::from_utf16_lossy(&buf);
    let s = s.trim_end_matches('\0').trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

pub fn enumerate_existing(open: &mut HashMap<usize, HidDev>) {
    let mut n: u32 = 0;
    let sz = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
    // SAFETY: Querying device count with null buffer.
    unsafe { GetRawInputDeviceList(null_mut(), &mut n, sz) };
    if n == 0 {
        return;
    }
    let mut list: Vec<RAWINPUTDEVICELIST> = vec![
        // SAFETY: `RAWINPUTDEVICELIST` is a POD struct.
        unsafe { std::mem::zeroed() };
        n as usize
    ];
    // SAFETY: `list` has `n` elements of size `sz`.
    let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut n, sz) };
    if got == u32::MAX {
        return;
    }
    for e in &list[..got as usize] {
        if e.dwType == RIM_TYPEHID {
            if let Some(d) = HidDev::open(e.hDevice) {
                open.insert(e.hDevice as usize, d);
            }
        }
    }
}

/// Reconciles `open` against the current system HID device list after resuming
/// from an in-game pause (when `RIDEV_REMOVE` stopped arrival/removal notices).
pub fn sync_existing(open: &mut HashMap<usize, HidDev>, on_device: &impl Fn(DeviceEvent)) {
    let mut n: u32 = 0;
    let sz = std::mem::size_of::<RAWINPUTDEVICELIST>() as u32;
    // SAFETY: Querying device count with null buffer.
    unsafe { GetRawInputDeviceList(null_mut(), &mut n, sz) };
    if n == 0 {
        for (_, d) in open.drain() {
            let name = friendly(&d.id);
            on_device(DeviceEvent::Disconnected { id: d.id, name });
        }
        return;
    }
    let mut list: Vec<RAWINPUTDEVICELIST> = vec![
        // SAFETY: `RAWINPUTDEVICELIST` is a POD struct.
        unsafe { std::mem::zeroed() };
        n as usize
    ];
    // SAFETY: `list` has `n` elements of size `sz`.
    let got = unsafe { GetRawInputDeviceList(list.as_mut_ptr(), &mut n, sz) };
    if got == u32::MAX {
        return;
    }
    let slice = &list[..got as usize];
    let gone: Vec<usize> = open
        .keys()
        .copied()
        .filter(|&k| {
            !slice
                .iter()
                .any(|e| e.dwType == RIM_TYPEHID && (e.hDevice as usize) == k)
        })
        .collect();
    for k in gone {
        if let Some(d) = open.remove(&k) {
            let name = friendly(&d.id);
            on_device(DeviceEvent::Disconnected { id: d.id, name });
        }
    }
    for e in slice {
        if e.dwType != RIM_TYPEHID {
            continue;
        }
        let key = e.hDevice as usize;
        if let std::collections::hash_map::Entry::Vacant(slot) = open.entry(key) {
            if let Some(d) = HidDev::open(e.hDevice) {
                let (id, name) = (d.id.clone(), friendly(&d.id));
                slot.insert(d);
                on_device(DeviceEvent::Connected { id, name });
            }
        }
    }
}

pub struct RawInputWindow {
    hwnd: HWND,
    _class: Vec<u16>,
    /// Reused for every `WM_INPUT`: grown to the largest packet seen, never
    /// shrunk. `u64` words so the `RAWINPUT` read from it is aligned.
    buf: Vec<u64>,
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: Forwards message parameters unchanged to `DefWindowProcW`.
    unsafe { DefWindowProcW(h, m, w, l) }
}

impl RawInputWindow {
    pub fn create() -> Option<RawInputWindow> {
        let class: Vec<u16> = "MarqueeRawInput\0".encode_utf16().collect();
        // SAFETY: Null module name returns the current executable's HINSTANCE.
        let hinst = unsafe { GetModuleHandleW(null()) };
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: null_mut(),
            hCursor: null_mut(),
            hbrBackground: null_mut(),
            lpszMenuName: null(),
            lpszClassName: class.as_ptr(),
        };
        // SAFETY: `class` is NUL-terminated and live during `RegisterClassW`.
        unsafe { RegisterClassW(&wc) };
        // SAFETY: Creates a message-only window with a valid NUL-terminated class name.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                hinst,
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }

        let devices = [
            RAWINPUTDEVICE {
                usUsagePage: USAGE_PAGE_GENERIC,
                usUsage: USAGE_JOYSTICK,
                dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                hwndTarget: hwnd,
            },
            RAWINPUTDEVICE {
                usUsagePage: USAGE_PAGE_GENERIC,
                usUsage: USAGE_GAMEPAD,
                dwFlags: RIDEV_INPUTSINK | RIDEV_DEVNOTIFY,
                hwndTarget: hwnd,
            },
        ];
        // SAFETY: `devices` is a valid slice of 2 `RAWINPUTDEVICE` structs targeting `hwnd`.
        let ok = unsafe {
            RegisterRawInputDevices(
                devices.as_ptr(),
                devices.len() as u32,
                std::mem::size_of::<RAWINPUTDEVICE>() as u32,
            )
        };
        if ok == 0 {
            // SAFETY: `hwnd` was created above and is not returned on error.
            unsafe { DestroyWindow(hwnd) };
            return None;
        }
        Some(RawInputWindow {
            hwnd,
            _class: class,
            buf: Vec::new(),
        })
    }

    /// Registers or unregisters background `WM_INPUT` + device-change delivery.
    /// While a game runs unfocused in front of the launcher, removing the sink
    /// prevents high-rate arcade pads from flooding the hidden queue.
    pub fn set_sink(&self, active: bool) -> bool {
        let (flags, target) = if active {
            (RIDEV_INPUTSINK | RIDEV_DEVNOTIFY, self.hwnd)
        } else {
            (RIDEV_REMOVE, null_mut())
        };
        let devices = [
            RAWINPUTDEVICE {
                usUsagePage: USAGE_PAGE_GENERIC,
                usUsage: USAGE_JOYSTICK,
                dwFlags: flags,
                hwndTarget: target,
            },
            RAWINPUTDEVICE {
                usUsagePage: USAGE_PAGE_GENERIC,
                usUsage: USAGE_GAMEPAD,
                dwFlags: flags,
                hwndTarget: target,
            },
        ];
        // SAFETY: `devices` is a valid slice of 2 `RAWINPUTDEVICE` structs; when
        // `RIDEV_REMOVE` is set, `hwndTarget` is null as required by Win32.
        let ok = unsafe {
            RegisterRawInputDevices(
                devices.as_ptr(),
                devices.len() as u32,
                std::mem::size_of::<RAWINPUTDEVICE>() as u32,
            )
        };
        ok != 0
    }

    /// Blocks until a message is queued for this thread (raw input, device change) or
    /// the timeout elapses — replaces a fixed-interval sleep so the input loop idles
    /// in the kernel instead of ticking 250×/sec.
    pub fn wait_message(&self, timeout: std::time::Duration) {
        let ms = timeout.as_millis().min((u32::MAX - 1) as u128) as u32;
        // SAFETY: `nCount == 0` allows `pHandles == null()`.
        unsafe { MsgWaitForMultipleObjects(0, null(), 0, ms, QS_ALLINPUT) };
    }

    /// Handle everything queued. With `parse` false, input reports are
    /// discarded unread (a game has the screen and nothing would act on them);
    /// device arrival and removal are still tracked.
    pub fn drain(
        &mut self,
        open: &mut HashMap<usize, HidDev>,
        on_device: &impl Fn(DeviceEvent),
        parse: bool,
    ) {
        // SAFETY: `MSG` is a POD Win32 struct initialized by `PeekMessageW`.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: `self.hwnd` is a valid message-only window owned by this thread.
        while unsafe { PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE) } != 0 {
            match msg.message {
                WM_INPUT if parse => handle_input(msg.lParam, open, &mut self.buf),
                WM_INPUT_DEVICE_CHANGE => {
                    let handle = msg.lParam as *mut c_void;
                    match msg.wParam as u32 {
                        GIDC_ARRIVAL => {
                            let key = handle as usize;
                            if let std::collections::hash_map::Entry::Vacant(e) = open.entry(key) {
                                if let Some(d) = HidDev::open(handle) {
                                    let (id, name) = (d.id.clone(), friendly(&d.id));
                                    e.insert(d);
                                    on_device(DeviceEvent::Connected { id, name });
                                }
                            }
                        }
                        GIDC_REMOVAL => {
                            if let Some(d) = open.remove(&(handle as usize)) {
                                let name = friendly(&d.id);
                                on_device(DeviceEvent::Disconnected { id: d.id, name });
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
            // SAFETY: `msg` was just retrieved from `PeekMessageW`.
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

fn handle_input(lparam: LPARAM, open: &mut HashMap<usize, HidDev>, buf: &mut Vec<u64>) {
    let hri = lparam as HRAWINPUT;
    let hdr = std::mem::size_of::<RAWINPUTHEADER>() as u32;
    let mut size: u32 = 0;
    // SAFETY: Querying required buffer size by passing null pointer.
    unsafe { GetRawInputData(hri, RID_INPUT, null_mut(), &mut size, hdr) };
    if size == 0 {
        return;
    }
    // Ensure `buf` is at least `size_of::<RAWINPUT>()` bytes so forming `&RAWINPUT`
    // below never references past the end of `buf` for small HID packets.
    let min_bytes = std::mem::size_of::<RAWINPUT>().max(size as usize);
    let words = min_bytes.div_ceil(8);
    if buf.len() < words {
        buf.resize(words, 0);
    }
    let mut cap = (buf.len() * 8).min(u32::MAX as usize) as u32;
    // SAFETY: `buf` has `cap` writable bytes aligned to 8 bytes.
    let got = unsafe {
        GetRawInputData(
            hri,
            RID_INPUT,
            buf.as_mut_ptr() as *mut c_void,
            &mut cap,
            hdr,
        )
    };
    if got == 0 || got == u32::MAX || (got as usize) < std::mem::size_of::<RAWINPUTHEADER>() + 8 {
        return;
    }
    let (dw_type, h_device, count, stride, data_offset) = {
        // SAFETY: `buf` is `u64`-aligned and at least `size_of::<RAWINPUT>()` bytes.
        let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
        let dw_type = raw.header.dwType;
        if dw_type != RIM_TYPEHID {
            return;
        }
        let h_device = raw.header.hDevice as usize;
        // SAFETY: `dw_type == RIM_TYPEHID`, so the `hid` union variant is active.
        let hid = unsafe { &raw.data.hid };
        let count = hid.dwCount;
        let stride = hid.dwSizeHid;
        let first = hid.bRawData.as_ptr();
        // SAFETY: `first` lies within `buf`'s `RAWINPUT` header region.
        let data_offset = unsafe { first.offset_from(buf.as_ptr() as *const u8) };
        (dw_type, h_device, count, stride, data_offset)
    };
    if dw_type != RIM_TYPEHID || stride == 0 || data_offset < 0 {
        return;
    }
    let data_offset = data_offset as usize;
    let Some(dev) = open.get_mut(&h_device) else {
        return;
    };
    let avail = (got as usize).saturating_sub(data_offset);
    let Some(needed) = (count as usize).checked_mul(stride as usize) else {
        return;
    };
    if needed > avail {
        return;
    }
    let base = buf.as_mut_ptr() as *mut u8;
    for i in 0..(count as usize) {
        // SAFETY: `data_offset + i * stride + stride <= got <= buf.len() * 8`,
        // and all shared `&RAWINPUT` borrows were dropped above.
        let report = unsafe { base.add(data_offset + i * (stride as usize)) };
        dev.parse_report(report, stride);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_handles_full_i32_range_without_overflow() {
        let cap = AxisCap {
            usage: 0x30,
            link: 0,
            lmin: i32::MIN,
            lmax: i32::MAX,
            bit_size: 32,
        };
        assert_eq!(normalize(i32::MIN as u32, &cap), -1.0);
        assert_eq!(normalize(i32::MAX as u32, &cap), 1.0);
        assert!(normalize(0, &cap).abs() < 1e-6);

        let u16_cap = AxisCap {
            usage: 0x30,
            link: 0,
            lmin: 0,
            lmax: 65535,
            bit_size: 16,
        };
        assert_eq!(normalize(0, &u16_cap), -1.0);
        assert_eq!(normalize(65535, &u16_cap), 1.0);
        assert!(normalize(32768, &u16_cap).abs() < 1e-3);
    }

    #[test]
    fn parse_hat_handles_standard_and_extreme_ranges() {
        let hat = HatCap {
            link: 0,
            lmin: 0,
            lmax: 7,
            bit_size: 4,
        };
        assert_eq!(parse_hat(0, &hat), (true, false, false, false)); // N
        assert_eq!(parse_hat(2, &hat), (false, true, false, false)); // E
        assert_eq!(parse_hat(4, &hat), (false, false, true, false)); // S
        assert_eq!(parse_hat(6, &hat), (false, false, false, true)); // W
        assert_eq!(parse_hat(8, &hat), (false, false, false, false)); // neutral

        // Full signed 32-bit bounds must not overflow.
        let wide = HatCap {
            link: 0,
            lmin: i32::MIN,
            lmax: i32::MAX,
            bit_size: 32,
        };
        assert_eq!(
            parse_hat(i32::MIN as u32, &wide),
            (true, false, false, false)
        );
        assert_eq!(parse_hat(0, &wide), (false, false, true, false));
    }
}
