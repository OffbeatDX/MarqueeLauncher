#[derive(Debug, Clone, PartialEq)]
pub struct MonInfo {
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub primary: bool,
    pub hmonitor: isize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TouchDev {
    /// `POINTER_DEVICE_INFO.device`: what `touchroute` assigns to a monitor.
    pub device: isize,
    pub kind: i32,
    pub monitor: isize,
    pub max_contacts: u16,
    pub product: String,
}

impl TouchDev {
    pub fn is_touch(&self) -> bool {
        self.kind == 3
    }
    fn kind_name(&self) -> &'static str {
        match self.kind {
            1 => "INTEGRATED_PEN",
            2 => "EXTERNAL_PEN",
            3 => "TOUCH",
            4 => "TOUCH_PAD",
            _ => "OTHER",
        }
    }
}

pub struct Snapshot {
    pub monitors: Vec<MonInfo>,
    pub devices: Vec<TouchDev>,
    pub sys_max_touches: i32,
    pub sys_digitizer: i32,
    pub chosen: Option<MonInfo>,
    pub reason: String,
}

impl Snapshot {
    pub fn signature(&self) -> String {
        let mons: Vec<String> = self
            .monitors
            .iter()
            .map(|m| {
                format!(
                    "{}{}:{}x{}",
                    if m.primary { "P" } else { "S" },
                    m.hmonitor,
                    m.width,
                    m.height
                )
            })
            .collect();
        let devs: Vec<String> = self
            .devices
            .iter()
            .map(|d| format!("{}@{}", d.kind, d.monitor))
            .collect();
        format!(
            "[{}]|[{}]|t{}->{}",
            mons.join(","),
            devs.join(","),
            self.sys_max_touches,
            self.chosen.as_ref().map(|m| m.hmonitor).unwrap_or(0)
        )
    }

    pub fn report(&self) -> String {
        let mut s = String::from("second-screen detection:");
        s.push_str(&format!("\n  monitors: {}", self.monitors.len()));
        for (i, m) in self.monitors.iter().enumerate() {
            s.push_str(&format!(
                "\n    [{i}] {}x{} @ ({},{}) {} hmon={}",
                m.width,
                m.height,
                m.left,
                m.top,
                if m.primary { "PRIMARY" } else { "secondary" },
                m.hmonitor
            ));
        }
        s.push_str(&format!("\n  pointer devices: {}", self.devices.len()));
        for (i, d) in self.devices.iter().enumerate() {
            s.push_str(&format!(
                "\n    [{i}] {} mon={} maxContacts={} \"{}\"",
                d.kind_name(),
                d.monitor,
                d.max_contacts,
                d.product
            ));
        }
        s.push_str(&format!(
            "\n  system touch: SM_MAXIMUMTOUCHES={} SM_DIGITIZER=0x{:02x} [{}]",
            self.sys_max_touches,
            self.sys_digitizer,
            digitizer_flags(self.sys_digitizer)
        ));
        s.push_str(&format!(
            "\n  decision: {} ({})",
            self.chosen
                .as_ref()
                .map(|m| format!("show grid on hmon={}", m.hmonitor))
                .unwrap_or_else(|| "no grid".into()),
            self.reason
        ));
        s
    }
}

fn digitizer_flags(flags: i32) -> String {
    let mut v = Vec::new();
    if flags & 0x01 != 0 {
        v.push("INTEGRATED_TOUCH");
    }
    if flags & 0x02 != 0 {
        v.push("EXTERNAL_TOUCH");
    }
    if flags & 0x04 != 0 {
        v.push("INTEGRATED_PEN");
    }
    if flags & 0x08 != 0 {
        v.push("EXTERNAL_PEN");
    }
    if flags & 0x40 != 0 {
        v.push("MULTI_INPUT");
    }
    if flags & 0x80 != 0 {
        v.push("READY");
    }
    if v.is_empty() {
        "none".into()
    } else {
        v.join("|")
    }
}

fn decide(
    monitors: &[MonInfo],
    devices: &[TouchDev],
    sys_max_touches: i32,
    override_idx: Option<usize>,
    allow_no_touch: bool,
    hold: Option<isize>,
) -> (Option<MonInfo>, String) {
    if monitors.len() < 2 {
        return (None, format!("need 2+ monitors, found {}", monitors.len()));
    }
    let non_primary: Vec<&MonInfo> = monitors.iter().filter(|m| !m.primary).collect();
    if let Some(i) = override_idx {
        if let Some(m) = non_primary.get(i) {
            return (
                Some((*m).clone()),
                format!("user-selected subscreen monitor #{}", i + 1),
            );
        }
    }
    let touch: Vec<&TouchDev> = devices.iter().filter(|d| d.is_touch()).collect();
    if touch.is_empty() && sys_max_touches <= 0 && !allow_no_touch {
        return (
            None,
            format!(
                "no touch detected (0 touch pointer devices, SM_MAXIMUMTOUCHES={sys_max_touches})"
            ),
        );
    }
    // While the launcher manages the touch assignment (touchroute.rs), where
    // touch is mapped is partly its own doing: during a game it sends touch to
    // the primary, and a replug resets it to Windows' choice until it is
    // re-asserted. Neither may move the marquee, so the monitor it is on stays
    // chosen for as long as it exists.
    if let Some(m) = hold.and_then(|h| non_primary.iter().find(|m| m.hmonitor == h)) {
        return (
            Some((*m).clone()),
            format!(
                "kept on hmon={} while the launcher manages touch",
                m.hmonitor
            ),
        );
    }
    if let Some(m) = monitors
        .iter()
        .find(|m| !m.primary && touch.iter().any(|d| d.monitor == m.hmonitor))
    {
        return (
            Some(m.clone()),
            "touch digitizer mapped to a non-primary monitor".into(),
        );
    }
    let where_ = if touch.is_empty() {
        if allow_no_touch {
            "no touchscreen — forced on by the no-touch setting".to_string()
        } else {
            format!("no pointer device enumerated, system reports touch (SM_MAXIMUMTOUCHES={sys_max_touches})")
        }
    } else {
        format!(
            "touch mapped to hmon={} (primary), not a 2nd monitor (Tablet PC remap?)",
            touch[0].monitor
        )
    };
    match non_primary.as_slice() {
        [only] => (
            Some((*only).clone()),
            format!("{where_} — using the only non-primary monitor"),
        ),
        _ => (
            None,
            format!(
                "{where_} — multiple non-primary monitors, pick the subscreen monitor in Settings"
            ),
        ),
    }
}

#[cfg(windows)]
fn sorted(mut monitors: Vec<MonInfo>) -> Vec<MonInfo> {
    monitors.sort_by_key(|m| (m.left, m.top));
    monitors
}

impl Snapshot {
    pub fn monitor_options(&self) -> Vec<String> {
        let mut out = vec!["Auto (detect touchscreen)".to_string()];
        for (i, m) in self.monitors.iter().filter(|m| !m.primary).enumerate() {
            let touch = self
                .devices
                .iter()
                .any(|d| d.is_touch() && d.monitor == m.hmonitor);
            let tag = if touch { " — touch" } else { "" };
            out.push(format!("{}: {}×{}{}", i + 1, m.width, m.height, tag));
        }
        out
    }
}

impl Snapshot {
    /// Choose the marquee's monitor from what was enumerated. Pure, so it is
    /// re-run every poll (the settings or `hold` may have changed) without
    /// enumerating again. `hold` is the monitor to keep while the launcher
    /// manages touch (see `decide`).
    pub fn decide(
        &mut self,
        override_idx: Option<usize>,
        allow_no_touch: bool,
        hold: Option<isize>,
    ) {
        let (chosen, reason) = decide(
            &self.monitors,
            &self.devices,
            self.sys_max_touches,
            override_idx,
            allow_no_touch,
            hold,
        );
        self.chosen = chosen;
        self.reason = reason;
    }
}

/// Enumerate monitors and pointer devices. Nothing is chosen until
/// [`Snapshot::decide`].
#[cfg(windows)]
pub fn snapshot() -> Snapshot {
    let monitors = sorted(enumerate());
    let devices = pointer_devices();
    let (sys_max_touches, sys_digitizer) = system_touch();
    Snapshot {
        monitors,
        devices,
        sys_max_touches,
        sys_digitizer,
        chosen: None,
        reason: "not decided yet".into(),
    }
}

#[cfg(not(windows))]
pub fn snapshot() -> Snapshot {
    Snapshot {
        monitors: Vec::new(),
        devices: Vec::new(),
        sys_max_touches: 0,
        sys_digitizer: 0,
        chosen: None,
        reason: "not windows".into(),
    }
}

/// The pointer devices alone (no monitors), for `touchroute`, which needs
/// the current assignment right before it changes it.
#[cfg(not(windows))]
pub fn pointer_devices() -> Vec<TouchDev> {
    Vec::new()
}

#[cfg(windows)]
fn system_touch() -> (i32, i32) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_DIGITIZER, SM_MAXIMUMTOUCHES,
    };
    // SAFETY: Plain-value calls with no preconditions.
    unsafe {
        (
            GetSystemMetrics(SM_MAXIMUMTOUCHES),
            GetSystemMetrics(SM_DIGITIZER),
        )
    }
}

#[cfg(windows)]
fn enumerate() -> Vec<MonInfo> {
    use windows_sys::Win32::Graphics::Gdi::EnumDisplayMonitors;

    let mut monitors: Vec<MonInfo> = Vec::new();
    // SAFETY: The LPARAM is a pointer to `monitors`, which outlives this
    // synchronous call; enum_proc casts it back to exactly that type and only
    // runs during it.
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_proc),
            &mut monitors as *mut Vec<MonInfo> as isize,
        );
    }
    monitors
}

#[cfg(windows)]
unsafe extern "system" fn enum_proc(
    hmon: windows_sys::Win32::Graphics::Gdi::HMONITOR,
    _hdc: windows_sys::Win32::Graphics::Gdi::HDC,
    _clip: *mut windows_sys::Win32::Foundation::RECT,
    data: windows_sys::Win32::Foundation::LPARAM,
) -> windows_sys::core::BOOL {
    use windows_sys::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO};
    use windows_sys::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;

    let monitors = &mut *(data as *mut Vec<MonInfo>);
    let mut mi: MONITORINFO = std::mem::zeroed();
    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
    if GetMonitorInfoW(hmon, &mut mi) != 0 {
        let r = mi.rcMonitor;
        monitors.push(MonInfo {
            left: r.left,
            top: r.top,
            width: r.right - r.left,
            height: r.bottom - r.top,
            primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0,
            hmonitor: hmon as isize,
        });
    }
    1
}

/// The pointer devices alone (no monitors), for `touchroute`, which needs
/// the current assignment right before it changes it.
#[cfg(windows)]
pub fn pointer_devices() -> Vec<TouchDev> {
    use windows_sys::Win32::UI::Controls::POINTER_DEVICE_INFO;
    use windows_sys::Win32::UI::Input::Pointer::GetPointerDevices;

    let mut out = Vec::new();
    // SAFETY: The first call only writes `count`. The second gets a buffer with
    // capacity for `cap` entries and is told `count == cap`, so it writes at
    // most that many (a grown device set fails the call instead), and set_len
    // is clamped to what was both allocated and written. POINTER_DEVICE_INFO is
    // plain data.
    unsafe {
        let mut count: u32 = 0;
        if GetPointerDevices(&mut count, std::ptr::null_mut()) == 0 || count == 0 {
            return out;
        }
        let cap = count as usize;
        let mut devices: Vec<POINTER_DEVICE_INFO> = Vec::with_capacity(cap);
        if GetPointerDevices(&mut count, devices.as_mut_ptr()) == 0 {
            return out;
        }
        // The second call rewrites `count` with the number actually filled. Never expose
        // more than we allocated (device set could grow) or more than was written (could
        // shrink) — either way `set_len` past initialized memory is UB.
        let filled = (count as usize).min(cap);
        devices.set_len(filled);
        for d in &devices {
            out.push(TouchDev {
                device: d.device as isize,
                kind: d.pointerDeviceType,
                monitor: d.monitor as isize,
                max_contacts: d.maxActiveContacts,
                product: utf16_to_string(&d.productString),
            });
        }
    }
    out
}

#[cfg(windows)]
fn utf16_to_string(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(primary: bool, hmon: isize) -> MonInfo {
        MonInfo {
            left: 0,
            top: 0,
            width: 1920,
            height: 1080,
            primary,
            hmonitor: hmon,
        }
    }
    fn touch(monitor: isize) -> TouchDev {
        TouchDev {
            device: 0x100 + monitor,
            kind: 3,
            monitor,
            max_contacts: 10,
            product: "Panel".into(),
        }
    }

    #[test]
    fn needs_at_least_two_monitors() {
        assert!(decide(&[mon(true, 1)], &[touch(0)], 10, None, false, None)
            .0
            .is_none());
        assert!(decide(&[], &[], 10, None, false, None).0.is_none());
    }

    #[test]
    fn no_touch_means_no_grid() {
        let mons = [mon(true, 1), mon(false, 2)];
        assert!(decide(&mons, &[], 0, None, false, None).0.is_none());
    }

    #[test]
    fn strict_touch_mapped_to_second_monitor() {
        let mons = [mon(true, 1), mon(false, 2)];
        let chosen = decide(&mons, &[touch(2)], 0, None, false, None).0.unwrap();
        assert_eq!(chosen.hmonitor, 2);
        assert!(!chosen.primary);
    }

    #[test]
    fn lenient_touch_present_but_remapped_to_primary() {
        let mons = [mon(true, 1), mon(false, 2)];
        let chosen = decide(&mons, &[touch(1)], 0, None, false, None).0.unwrap();
        assert_eq!(chosen.hmonitor, 2);
    }

    #[test]
    fn lenient_system_metric_only() {
        let mons = [mon(true, 1), mon(false, 2)];
        let chosen = decide(&mons, &[], 10, None, false, None).0.unwrap();
        assert_eq!(chosen.hmonitor, 2);
    }

    #[test]
    fn three_monitors_strict_picks_the_touch_monitor() {
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        let chosen = decide(&mons, &[touch(3)], 0, None, false, None).0.unwrap();
        assert_eq!(chosen.hmonitor, 3);
    }

    #[test]
    fn three_monitors_ambiguous_needs_user_pick() {
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        assert!(decide(&mons, &[touch(1)], 0, None, false, None).0.is_none());
    }

    #[test]
    fn no_touch_override_forces_grid_on_single_non_primary() {
        let mons = [mon(true, 1), mon(false, 2)];
        let chosen = decide(&mons, &[], 0, None, true, None).0.unwrap();
        assert_eq!(chosen.hmonitor, 2);
    }

    #[test]
    fn no_touch_override_still_ambiguous_with_multiple_non_primary() {
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        assert!(decide(&mons, &[], 0, None, true, None).0.is_none());
        let chosen = decide(&mons, &[], 0, Some(1), true, None).0.unwrap();
        assert_eq!(chosen.hmonitor, 3);
    }

    #[test]
    fn override_selects_monitor_by_index() {
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        let chosen = decide(&mons, &[touch(1)], 0, Some(1), false, None)
            .0
            .unwrap();
        assert_eq!(chosen.hmonitor, 3);
    }

    #[test]
    fn override_stale_index_falls_back_to_auto() {
        let mons = [mon(true, 1), mon(false, 2)];
        let chosen = decide(&mons, &[touch(2)], 0, Some(1), false, None)
            .0
            .unwrap();
        assert_eq!(chosen.hmonitor, 2);
    }

    #[test]
    fn held_monitor_survives_touch_moved_to_the_primary() {
        // Three monitors, auto: touch on #3 picks #3. The launcher then sends
        // touch to the primary for a game, which alone would be ambiguous and
        // hide the marquee; held, the choice does not move.
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        assert_eq!(
            decide(&mons, &[touch(3)], 0, None, false, None)
                .0
                .unwrap()
                .hmonitor,
            3
        );
        assert!(decide(&mons, &[touch(1)], 0, None, false, None).0.is_none());
        let held = decide(&mons, &[touch(1)], 0, None, false, Some(3))
            .0
            .unwrap();
        assert_eq!(held.hmonitor, 3);
    }

    #[test]
    fn held_monitor_wins_over_where_a_replug_mapped_touch() {
        // A replug mid-session maps touch wherever Windows likes (here #2);
        // the marquee stays on #3, where the launcher re-asserts touch.
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        let held = decide(&mons, &[touch(2)], 0, None, false, Some(3))
            .0
            .unwrap();
        assert_eq!(held.hmonitor, 3);
    }

    #[test]
    fn held_monitor_is_stable_across_repeated_decisions() {
        // Two monitors: the lenient case already keeps #2 whichever way touch
        // points, and holding it never flaps between polls.
        let mons = [mon(true, 1), mon(false, 2)];
        for devs in [[touch(2)], [touch(1)], [touch(2)], [touch(1)]] {
            assert_eq!(
                decide(&mons, &devs, 0, None, false, Some(2))
                    .0
                    .unwrap()
                    .hmonitor,
                2
            );
            assert_eq!(
                decide(&mons, &devs, 0, None, false, None)
                    .0
                    .unwrap()
                    .hmonitor,
                2
            );
        }
    }

    #[test]
    fn a_held_monitor_that_is_gone_or_primary_is_ignored() {
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        // Unplugged: back to detection (touch on #2).
        assert_eq!(
            decide(&mons, &[touch(2)], 0, None, false, Some(9))
                .0
                .unwrap()
                .hmonitor,
            2
        );
        // Never the primary.
        assert!(decide(&mons, &[touch(1)], 0, None, false, Some(1))
            .0
            .is_none());
    }

    #[test]
    fn the_user_pick_beats_a_held_monitor() {
        let mons = [mon(true, 1), mon(false, 2), mon(false, 3)];
        let chosen = decide(&mons, &[touch(1)], 0, Some(0), false, Some(3))
            .0
            .unwrap();
        assert_eq!(chosen.hmonitor, 2);
    }

    #[test]
    fn holding_does_not_conjure_a_marquee_without_touch() {
        let mons = [mon(true, 1), mon(false, 2)];
        assert!(decide(&mons, &[], 0, None, false, Some(2)).0.is_none());
        assert!(
            decide(&[mon(true, 1)], &[touch(1)], 0, None, false, Some(1))
                .0
                .is_none()
        );
    }

    #[test]
    fn options_exclude_the_primary_monitor() {
        let snap = Snapshot {
            monitors: vec![mon(true, 1), mon(false, 2)],
            devices: vec![],
            sys_max_touches: 0,
            sys_digitizer: 0,
            chosen: None,
            reason: String::new(),
        };
        assert_eq!(snap.monitor_options().len(), 2);
    }
}
