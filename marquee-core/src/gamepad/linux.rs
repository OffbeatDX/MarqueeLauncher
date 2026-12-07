//! Linux joystick/gamepad backend using the kernel `/dev/input/js*` interface.
//!
//! Pure decoding and parsing helpers live at the top of this module so they
//! compile and run unit tests on every platform (including Windows), while the
//! `libc` / `ioctl` / `inotify` / `poll` implementation is gated on
//! `#[cfg(target_os = "linux")]`.

/// Kernel joystick event type: button press/release (`JS_EVENT_BUTTON`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const JS_EVENT_BUTTON: u8 = 0x01;

/// Kernel joystick event type: axis motion (`JS_EVENT_AXIS`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const JS_EVENT_AXIS: u8 = 0x02;

/// Kernel joystick flag OR'd into `kind` for synthetic initial-state events
/// (`JS_EVENT_INIT`).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const JS_EVENT_INIT: u8 = 0x80;

#[cfg(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "sparc",
    target_arch = "sparc64"
))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const IOC_DIRSHIFT: u32 = 29;

#[cfg(not(any(
    target_arch = "mips",
    target_arch = "mips64",
    target_arch = "powerpc",
    target_arch = "powerpc64",
    target_arch = "sparc",
    target_arch = "sparc64"
)))]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const IOC_DIRSHIFT: u32 = 30;

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
const IOC_READ: u32 = 2;

/// Compute a Linux `_IOC(_IOC_READ, ty, nr, size)` / `_IOR` request code.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const fn ioc_read(ty: u8, nr: u8, size: u32) -> u32 {
    (IOC_READ << IOC_DIRSHIFT) | (size << 16) | ((ty as u32) << 8) | (nr as u32)
}

/// `JSIOCGAXES`: `_IOR('j', 0x11, __u8)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const JSIOCGAXES: u32 = ioc_read(b'j', 0x11, 1);

/// `JSIOCGBUTTONS`: `_IOR('j', 0x12, __u8)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const JSIOCGBUTTONS: u32 = ioc_read(b'j', 0x12, 1);

/// `JSIOCGNAME(256)`: `_IOC(_IOC_READ, 'j', 0x13, 256)`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const JSIOCGNAME_256: u32 = ioc_read(b'j', 0x13, 256);

/// Kernel `struct js_event` from `<linux/joystick.h>` (8 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct JsEvent {
    pub time: u32,
    pub value: i16,
    pub kind: u8,
    pub number: u8,
}

/// Extract `N` from a `/dev/input` entry name like `"js0"` or `"js12"`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_js_index(file_name: &str) -> Option<usize> {
    let rest = file_name.strip_prefix("js")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Parse a hex `u16` from sysfs files such as `/sys/class/input/jsN/device/id/vendor`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn parse_sysfs_hex(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    if hex.is_empty() {
        return None;
    }
    u16::from_str_radix(hex, 16).ok()
}

/// Build a stable device ID matching the Windows format so `friendly(&id)`
/// produces clean display names.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn build_linux_id(name: &str, vid: u16, pid: u16) -> String {
    let trimmed = name.trim();
    let product = if trimmed.is_empty() {
        "Controller"
    } else {
        trimmed
    };
    format!("{product} (Vendor: {vid:04x} Product: {pid:04x})")
}

/// Map a signed 16-bit kernel axis sample (`-32768..=32767`) onto `-1.0..=1.0`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn normalize_axis(v: i16) -> f64 {
    (f64::from(v) / 32767.0).clamp(-1.0, 1.0)
}

/// Apply a single decoded `JsEvent` to a device's button/axis state and report counter.
///
/// Returns `true` when `ev` was a recognized button or axis event.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn apply_js_event(
    buttons: &mut Vec<bool>,
    axes: &mut Vec<f64>,
    reports: &mut u64,
    ev: JsEvent,
) -> bool {
    let kind = ev.kind & !JS_EVENT_INIT;
    let idx = usize::from(ev.number);
    match kind {
        JS_EVENT_BUTTON => {
            if idx >= buttons.len() {
                buttons.resize(idx + 1, false);
            }
            buttons[idx] = ev.value != 0;
            *reports = reports.wrapping_add(1);
            true
        }
        JS_EVENT_AXIS => {
            if idx >= axes.len() {
                axes.resize(idx + 1, 0.0);
            }
            axes[idx] = normalize_axis(ev.value);
            *reports = reports.wrapping_add(1);
            true
        }
        _ => false,
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::{
        apply_js_event, build_linux_id, parse_js_index, parse_sysfs_hex, JsEvent, JSIOCGAXES,
        JSIOCGBUTTONS, JSIOCGNAME_256,
    };
    use crate::gamepad::{friendly, DeviceEvent};
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::time::{Duration, Instant};

    /// Periodic rescan interval used only if `inotify` setup fails.
    const FALLBACK_RESCAN_INTERVAL: Duration = Duration::from_secs(1);

    /// Bounded retry window when a newly created `/dev/input/jsN` briefly
    /// returns `EACCES` before `udev` finishes applying ACLs.
    const EACCES_RETRY_WINDOW: Duration = Duration::from_secs(2);

    /// Maximum poll wait while an `EACCES` retry window is active.
    const EACCES_RETRY_POLL_CAP: Duration = Duration::from_millis(50);

    /// Cap read syscalls per device per drain tick so a misbehaving virtual
    /// device cannot starve the loop.
    const MAX_READS_PER_DRAIN: usize = 64;

    enum OpenError {
        AccessDenied,
        Other,
    }

    pub struct JsDev {
        pub id: String,
        pub name: String,
        pub buttons: Vec<bool>,
        pub axes: Vec<f64>,
        pub reports: u64,
        js_index: usize,
        fd: OwnedFd,
    }

    impl JsDev {
        fn open(js_index: usize) -> Result<Self, OpenError> {
            let path = format!("/dev/input/js{js_index}");
            let c_path = CString::new(path).map_err(|_| OpenError::Other)?;

            // SAFETY: `c_path` is a valid NUL-terminated path string and flags
            // request read-only non-blocking open with close-on-exec.
            let raw_fd = unsafe {
                libc::open(
                    c_path.as_ptr(),
                    libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                )
            };
            if raw_fd < 0 {
                return match std::io::Error::last_os_error().raw_os_error() {
                    Some(libc::EACCES) => Err(OpenError::AccessDenied),
                    _ => Err(OpenError::Other),
                };
            }

            // SAFETY: `raw_fd >= 0` was just returned by `libc::open` and is
            // uniquely owned by this `OwnedFd`.
            let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

            let mut n_axes: u8 = 0;
            // SAFETY: `fd` is an open joystick fd and `JSIOCGAXES` writes one `u8`
            // into `n_axes`.
            let axes_ok = unsafe {
                libc::ioctl(
                    fd.as_raw_fd(),
                    JSIOCGAXES as libc::Ioctl,
                    std::ptr::from_mut(&mut n_axes),
                ) >= 0
            };

            let mut n_buttons: u8 = 0;
            // SAFETY: `fd` is an open joystick fd and `JSIOCGBUTTONS` writes one `u8`
            // into `n_buttons`.
            let buttons_ok = unsafe {
                libc::ioctl(
                    fd.as_raw_fd(),
                    JSIOCGBUTTONS as libc::Ioctl,
                    std::ptr::from_mut(&mut n_buttons),
                ) >= 0
            };

            if !axes_ok && !buttons_ok {
                return Err(OpenError::Other);
            }

            let mut name_buf = [0u8; 256];
            // SAFETY: `fd` is an open joystick fd and `JSIOCGNAME_256` writes at
            // most 256 bytes into `name_buf`.
            let name_len = unsafe {
                libc::ioctl(
                    fd.as_raw_fd(),
                    JSIOCGNAME_256 as libc::Ioctl,
                    name_buf.as_mut_ptr().cast::<libc::c_char>(),
                )
            };
            let raw_name = if name_len > 0 {
                let slice = &name_buf[..(name_len as usize).min(name_buf.len())];
                let nul_trimmed = slice.split(|&b| b == 0).next().unwrap_or(&[]);
                String::from_utf8_lossy(nul_trimmed).into_owned()
            } else {
                String::new()
            };

            let vid = read_sysfs_id(js_index, "vendor");
            let pid = read_sysfs_id(js_index, "product");
            let id = build_linux_id(&raw_name, vid, pid);
            let name = friendly(&id);

            Ok(Self {
                id,
                name,
                buttons: vec![false; usize::from(n_buttons)],
                axes: vec![0.0; usize::from(n_axes)],
                reports: 0,
                js_index,
                fd,
            })
        }

        /// Drain all currently queued `JsEvent`s from this device.
        ///
        /// When `parse` is `false`, pending kernel bytes are still drained and
        /// button/axis state stays in sync with delta events, while `reports` is
        /// left untouched so `NavState` resume tracking matches Windows.
        ///
        /// Returns `false` if the device disconnected or errored fatally.
        fn drain_events(&mut self, parse: bool) -> bool {
            let mut buf = [JsEvent::default(); 64];
            let ev_size = std::mem::size_of::<JsEvent>();
            for _ in 0..MAX_READS_PER_DRAIN {
                // SAFETY: `self.fd` is an open joystick fd, `buf` is a valid
                // writable array of `#[repr(C)]` POD `JsEvent` structs, and
                // `size_of_val(&buf)` matches its byte length.
                let n = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        buf.as_mut_ptr().cast::<libc::c_void>(),
                        std::mem::size_of_val(&buf),
                    )
                };
                if n > 0 {
                    let count = (n as usize) / ev_size;
                    for &ev in &buf[..count] {
                        if parse {
                            apply_js_event(
                                &mut self.buttons,
                                &mut self.axes,
                                &mut self.reports,
                                ev,
                            );
                        } else {
                            let mut ignored = 0u64;
                            apply_js_event(&mut self.buttons, &mut self.axes, &mut ignored, ev);
                        }
                    }
                    if count < buf.len() {
                        break;
                    }
                } else if n == 0 {
                    return false;
                } else {
                    match std::io::Error::last_os_error().raw_os_error() {
                        Some(e) if e == libc::EAGAIN || e == libc::EWOULDBLOCK => break,
                        Some(libc::EINTR) => continue,
                        // ENODEV, EIO, and any other fatal read error indicate disconnect.
                        _ => return false,
                    }
                }
            }
            true
        }
    }

    fn read_sysfs_id(js_index: usize, field: &str) -> u16 {
        let path = format!("/sys/class/input/js{js_index}/device/id/{field}");
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| parse_sysfs_hex(&s))
            .unwrap_or(0)
    }

    fn list_js_indices() -> Vec<usize> {
        let Ok(entries) = std::fs::read_dir("/dev/input") else {
            return Vec::new();
        };
        let mut indices = Vec::new();
        for entry in entries.flatten() {
            if let Some(idx) = entry.file_name().to_str().and_then(parse_js_index) {
                indices.push(idx);
            }
        }
        indices.sort_unstable();
        indices
    }

    fn open_inotify() -> Option<OwnedFd> {
        // SAFETY: Valid flags for `inotify_init1`; no pointer arguments.
        let raw_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if raw_fd < 0 {
            log::warn!(
                "gamepad: inotify_init1 failed ({}); falling back to periodic rescan",
                std::io::Error::last_os_error()
            );
            return None;
        }
        // SAFETY: `raw_fd >= 0` was just returned by `inotify_init1` and is
        // uniquely owned by this `OwnedFd`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let watch_path = c"/dev/input";
        // SAFETY: `fd` is a valid inotify fd and `watch_path` is a NUL-terminated C string.
        let wd = unsafe {
            libc::inotify_add_watch(
                fd.as_raw_fd(),
                watch_path.as_ptr(),
                libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB,
            )
        };
        if wd < 0 {
            log::warn!(
                "gamepad: inotify_add_watch(/dev/input) failed ({}); falling back to periodic rescan",
                std::io::Error::last_os_error()
            );
            return None;
        }
        Some(fd)
    }

    struct InotifyDrain {
        rescan: bool,
        watch_broken: bool,
    }

    /// Drain all queued inotify events. Reports whether any `js*` entry changed
    /// (or the queue overflowed) and whether the watch itself was invalidated.
    fn drain_inotify(fd: &OwnedFd) -> InotifyDrain {
        let mut buf = [0u8; 4096];
        let mut rescan = false;
        let mut watch_broken = false;
        let hdr_size = std::mem::size_of::<libc::inotify_event>();

        for _ in 0..32 {
            // SAFETY: `fd` is a valid open inotify fd and `buf` is a valid writable
            // 4096-byte buffer.
            let n = unsafe {
                libc::read(
                    fd.as_raw_fd(),
                    buf.as_mut_ptr().cast::<libc::c_void>(),
                    buf.len(),
                )
            };
            if n <= 0 {
                if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                    continue;
                }
                break;
            }
            let n = n as usize;
            let mut offset = 0;
            while offset + hdr_size <= n {
                // SAFETY: `offset + hdr_size <= n <= buf.len()`, so the byte range
                // covers a full `libc::inotify_event` header; `read_unaligned` avoids
                // any alignment assumptions on `buf`.
                let ev = unsafe {
                    std::ptr::read_unaligned(buf.as_ptr().add(offset).cast::<libc::inotify_event>())
                };
                let name_len = ev.len as usize;
                let step = hdr_size.saturating_add(name_len);
                if step == 0 || offset.saturating_add(step) > n {
                    break;
                }
                if ev.mask & (libc::IN_Q_OVERFLOW | libc::IN_IGNORED | libc::IN_DELETE_SELF) != 0 {
                    rescan = true;
                    if ev.mask & (libc::IN_IGNORED | libc::IN_DELETE_SELF) != 0 {
                        // Watch removed or directory deleted: fall back to periodic rescan.
                        watch_broken = true;
                        break;
                    }
                } else if name_len > 0 {
                    let raw = &buf[offset + hdr_size..offset + step];
                    let name_bytes = raw.split(|&b| b == 0).next().unwrap_or(&[]);
                    if std::str::from_utf8(name_bytes)
                        .ok()
                        .and_then(parse_js_index)
                        .is_some()
                    {
                        rescan = true;
                    }
                }
                offset += step;
            }
            if watch_broken {
                break;
            }
        }
        InotifyDrain {
            rescan,
            watch_broken,
        }
    }

    pub struct LinuxInput {
        inotify_fd: Option<OwnedFd>,
        next_handle: usize,
        errored_handles: Vec<usize>,
        pending_rescan: bool,
        retry_until: Option<Instant>,
        last_fallback_scan: Instant,
        pollfds: Vec<libc::pollfd>,
        polled_handles: Vec<usize>,
    }

    impl LinuxInput {
        pub fn new() -> Self {
            Self {
                inotify_fd: open_inotify(),
                next_handle: 1,
                errored_handles: Vec::new(),
                pending_rescan: false,
                retry_until: None,
                last_fallback_scan: Instant::now(),
                pollfds: Vec::new(),
                polled_handles: Vec::new(),
            }
        }

        fn alloc_handle(&mut self) -> usize {
            let h = self.next_handle;
            self.next_handle = self.next_handle.wrapping_add(1).max(1);
            h
        }

        /// Open all `/dev/input/js*` devices present at startup without emitting
        /// `Connected` notifications (matching Windows `enumerate_existing`).
        pub fn enumerate_existing(&mut self, open: &mut HashMap<usize, JsDev>) {
            let mut saw_eacces = false;
            for js_index in list_js_indices() {
                if open.values().any(|d| d.js_index == js_index) {
                    continue;
                }
                match JsDev::open(js_index) {
                    Ok(mut dev) => {
                        if dev.drain_events(true) {
                            let handle = self.alloc_handle();
                            open.insert(handle, dev);
                        }
                    }
                    Err(OpenError::AccessDenied) => saw_eacces = true,
                    Err(OpenError::Other) => {}
                }
            }
            if saw_eacces {
                self.retry_until = Some(Instant::now() + EACCES_RETRY_WINDOW);
            }
        }

        /// Drain all open joystick fds and handle hotplug arrivals/removals.
        pub fn drain(
            &mut self,
            open: &mut HashMap<usize, JsDev>,
            on_device: &impl Fn(DeviceEvent),
            parse: bool,
        ) {
            // 1. Disconnect handles already flagged by `poll()`.
            for h in self.errored_handles.drain(..) {
                if let Some(dev) = open.remove(&h) {
                    on_device(DeviceEvent::Disconnected {
                        id: dev.id,
                        name: dev.name,
                    });
                }
            }

            // 2. Drain events from all open devices; disconnect any returning EOF/ENODEV/EIO.
            let mut disconnected = Vec::new();
            for (&h, dev) in open.iter_mut() {
                if !dev.drain_events(parse) {
                    disconnected.push(h);
                }
            }
            for h in disconnected {
                if let Some(dev) = open.remove(&h) {
                    on_device(DeviceEvent::Disconnected {
                        id: dev.id,
                        name: dev.name,
                    });
                }
            }

            // 3. Process inotify events or fallback rescan timer.
            let now = Instant::now();
            let mut watch_broken = false;
            if let Some(ref fd) = self.inotify_fd {
                let drained = drain_inotify(fd);
                if drained.rescan {
                    self.pending_rescan = true;
                }
                watch_broken = drained.watch_broken;
                if let Some(deadline) = self.retry_until {
                    if now < deadline {
                        self.pending_rescan = true;
                    } else {
                        self.retry_until = None;
                    }
                }
            } else if now.saturating_duration_since(self.last_fallback_scan)
                >= FALLBACK_RESCAN_INTERVAL
            {
                self.last_fallback_scan = now;
                self.pending_rescan = true;
            }
            if watch_broken {
                self.inotify_fd = None;
                self.last_fallback_scan = now;
            }

            if self.pending_rescan {
                self.pending_rescan = false;
                let mut saw_eacces = false;
                for js_index in list_js_indices() {
                    if open.values().any(|d| d.js_index == js_index) {
                        continue;
                    }
                    match JsDev::open(js_index) {
                        Ok(mut dev) => {
                            if dev.drain_events(parse) {
                                let handle = self.alloc_handle();
                                let id = dev.id.clone();
                                let name = dev.name.clone();
                                open.insert(handle, dev);
                                on_device(DeviceEvent::Connected { id, name });
                            }
                        }
                        Err(OpenError::AccessDenied) => saw_eacces = true,
                        Err(OpenError::Other) => {}
                    }
                }
                if saw_eacces {
                    if self.retry_until.is_none() {
                        self.retry_until = Some(now + EACCES_RETRY_WINDOW);
                    }
                } else {
                    self.retry_until = None;
                }
            }
        }

        /// Block in `libc::poll()` across all open joystick fds and the inotify fd
        /// until input arrives, hotplug occurs, or `timeout` elapses.
        pub fn poll(&mut self, open: &HashMap<usize, JsDev>, timeout: Duration) {
            self.pollfds.clear();
            self.polled_handles.clear();

            for (&handle, dev) in open {
                self.pollfds.push(libc::pollfd {
                    fd: dev.fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                self.polled_handles.push(handle);
            }

            let has_inotify = if let Some(ref fd) = self.inotify_fd {
                self.pollfds.push(libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                });
                true
            } else {
                false
            };

            let effective_timeout = if self.retry_until.is_some() {
                timeout.min(EACCES_RETRY_POLL_CAP)
            } else {
                timeout
            };

            if self.pollfds.is_empty() {
                std::thread::sleep(effective_timeout);
                return;
            }

            let timeout_ms = if effective_timeout.is_zero() {
                0
            } else {
                effective_timeout.as_millis().clamp(1, i32::MAX as u128) as libc::c_int
            };
            // SAFETY: `self.pollfds` is a valid mutable slice of `pollfd` entries
            // whose length matches the `nfds` argument.
            let ret = unsafe {
                libc::poll(
                    self.pollfds.as_mut_ptr(),
                    self.pollfds.len() as libc::nfds_t,
                    timeout_ms,
                )
            };

            if ret > 0 {
                for (&handle, pfd) in self.polled_handles.iter().zip(&self.pollfds) {
                    if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                        self.errored_handles.push(handle);
                    }
                }
                if has_inotify {
                    if let Some(pfd) = self.pollfds.get(self.polled_handles.len()) {
                        if pfd.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                            // Inotify watch broke; drop it so periodic fallback rescan takes over.
                            self.inotify_fd = None;
                            self.last_fallback_scan = Instant::now();
                        }
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) use imp::{JsDev, LinuxInput};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gamepad::friendly;

    #[test]
    fn js_event_layout_is_8_bytes() {
        assert_eq!(std::mem::size_of::<JsEvent>(), 8);
    }

    #[test]
    fn ioctl_request_codes_match_linux_uapi() {
        #[cfg(not(any(
            target_arch = "mips",
            target_arch = "mips64",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "sparc",
            target_arch = "sparc64"
        )))]
        {
            assert_eq!(JSIOCGAXES, 0x8001_6a11);
            assert_eq!(JSIOCGBUTTONS, 0x8001_6a12);
            assert_eq!(JSIOCGNAME_256, 0x8100_6a13);
        }
    }

    #[test]
    fn parse_js_index_cases() {
        assert_eq!(parse_js_index("js0"), Some(0));
        assert_eq!(parse_js_index("js12"), Some(12));
        assert_eq!(parse_js_index("event0"), None);
        assert_eq!(parse_js_index("js"), None);
        assert_eq!(parse_js_index("js0a"), None);
        assert_eq!(parse_js_index("js+1"), None);
    }

    #[test]
    fn parse_sysfs_hex_cases() {
        assert_eq!(parse_sysfs_hex("045e\n"), Some(0x045e));
        assert_eq!(parse_sysfs_hex("0x1234"), Some(0x1234));
        assert_eq!(parse_sysfs_hex("0Xabcd\r\n"), Some(0xabcd));
        assert_eq!(parse_sysfs_hex(""), None);
        assert_eq!(parse_sysfs_hex("   \n"), None);
        assert_eq!(parse_sysfs_hex("zzzz"), None);
    }

    #[test]
    fn build_linux_id_formats_and_round_trips_friendly() {
        let id = build_linux_id("Microsoft Xbox Series S|X Controller", 0x045e, 0x0b12);
        assert_eq!(
            id,
            "Microsoft Xbox Series S|X Controller (Vendor: 045e Product: 0b12)"
        );
        assert_eq!(friendly(&id), "Microsoft Xbox Series S|X Controller");

        let empty = build_linux_id("", 0x1234, 0x000a);
        assert_eq!(empty, "Controller (Vendor: 1234 Product: 000a)");
        assert_eq!(friendly(&empty), "Controller");

        let whitespace = build_linux_id("   \t\n ", 0, 0);
        assert_eq!(whitespace, "Controller (Vendor: 0000 Product: 0000)");
        assert_eq!(friendly(&whitespace), "Controller");
    }

    #[test]
    fn normalize_axis_bounds_and_clamping() {
        assert_eq!(normalize_axis(0), 0.0);
        assert_eq!(normalize_axis(32767), 1.0);
        assert_eq!(normalize_axis(-32767), -1.0);
        assert_eq!(normalize_axis(i16::MIN), -1.0);
        assert!((normalize_axis(16384) - (16384.0 / 32767.0)).abs() < 1e-12);
    }

    #[test]
    fn apply_js_event_updates_buttons_axes_init_and_grows_safely() {
        let mut buttons = vec![false; 2];
        let mut axes = vec![0.0; 1];
        let mut reports = 0u64;

        // Button press & release.
        assert!(apply_js_event(
            &mut buttons,
            &mut axes,
            &mut reports,
            JsEvent {
                time: 10,
                value: 1,
                kind: JS_EVENT_BUTTON,
                number: 1,
            },
        ));
        assert_eq!(buttons, vec![false, true]);
        assert_eq!(reports, 1);

        assert!(apply_js_event(
            &mut buttons,
            &mut axes,
            &mut reports,
            JsEvent {
                time: 20,
                value: 0,
                kind: JS_EVENT_BUTTON,
                number: 1,
            },
        ));
        assert_eq!(buttons, vec![false, false]);
        assert_eq!(reports, 2);

        // Axis move including i16::MIN clamping.
        assert!(apply_js_event(
            &mut buttons,
            &mut axes,
            &mut reports,
            JsEvent {
                time: 30,
                value: i16::MIN,
                kind: JS_EVENT_AXIS,
                number: 0,
            },
        ));
        assert_eq!(axes, vec![-1.0]);
        assert_eq!(reports, 3);

        // JS_EVENT_INIT masked cleanly and out-of-range indices grow safely.
        assert!(apply_js_event(
            &mut buttons,
            &mut axes,
            &mut reports,
            JsEvent {
                time: 40,
                value: 1,
                kind: JS_EVENT_BUTTON | JS_EVENT_INIT,
                number: 5,
            },
        ));
        assert_eq!(buttons, vec![false, false, false, false, false, true]);
        assert_eq!(reports, 4);

        assert!(apply_js_event(
            &mut buttons,
            &mut axes,
            &mut reports,
            JsEvent {
                time: 50,
                value: 32767,
                kind: JS_EVENT_AXIS | JS_EVENT_INIT,
                number: 3,
            },
        ));
        assert_eq!(axes, vec![-1.0, 0.0, 0.0, 1.0]);
        assert_eq!(reports, 5);

        // Unknown event kind is ignored and does not bump reports.
        assert!(!apply_js_event(
            &mut buttons,
            &mut axes,
            &mut reports,
            JsEvent {
                time: 60,
                value: 1,
                kind: 0x04,
                number: 0,
            },
        ));
        assert_eq!(reports, 5);
    }
}
