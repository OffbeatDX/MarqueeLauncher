#[derive(Debug, Clone, PartialEq)]
pub struct MonInfo {
    /// Output connector on Linux (e.g. HDMI-A-1), empty on Windows.
    pub name: String,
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
    /// Linux uses the input event number plus one.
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
                    "{}{}:{}x{}{}",
                    if m.primary { "P" } else { "S" },
                    m.hmonitor,
                    m.width,
                    m.height,
                    m.name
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
            if !m.name.is_empty() {
                s.push_str(&format!(" ({})", m.name));
            }
        }
        s.push_str(&format!("\n  pointer devices: {}", self.devices.len()));
        for (i, d) in self.devices.iter().enumerate() {
            if cfg!(target_os = "linux") {
                let display = if d.monitor == 0 {
                    "unmapped".to_owned()
                } else {
                    format!("mon={}", d.monitor)
                };
                s.push_str(&format!(
                    "\n    [{i}] {} {display} \"{}\"",
                    d.kind_name(),
                    d.product
                ));
                continue;
            }
            s.push_str(&format!(
                "\n    [{i}] {} mon={} maxContacts={} \"{}\"",
                d.kind_name(),
                d.monitor,
                d.max_contacts,
                d.product
            ));
        }
        #[cfg(not(target_os = "linux"))]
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

#[cfg(not(target_os = "linux"))]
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
        if cfg!(target_os = "linux") {
            return (None, "no touchscreen detected".into());
        }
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
    } else if cfg!(target_os = "linux") && touch[0].monitor == 0 {
        "touchscreen detected (unmapped to a specific display)".into()
    } else if cfg!(target_os = "linux") {
        format!("touch mapped to hmon={} (primary)", touch[0].monitor)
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

#[cfg(any(windows, target_os = "linux"))]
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
            if m.name.is_empty() {
                out.push(format!("{}: {}×{}{}", i + 1, m.width, m.height, tag));
            } else {
                out.push(format!(
                    "{}: {} ({}×{}){}",
                    i + 1,
                    m.name,
                    m.width,
                    m.height,
                    tag
                ));
            }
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

#[cfg(target_os = "linux")]
pub fn snapshot() -> Snapshot {
    let monitors = linux::enumerate();
    let devices = linux::touchscreens(&monitors);
    Snapshot {
        monitors,
        sys_max_touches: if devices.is_empty() { 0 } else { 10 },
        devices,
        sys_digitizer: 0,
        chosen: None,
        reason: "not decided yet".into(),
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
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

/// Read touchscreens without querying the desktop for monitor assignments.
#[cfg(target_os = "linux")]
pub fn pointer_devices() -> Vec<TouchDev> {
    linux::touchscreens(&[])
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn pointer_devices() -> Vec<TouchDev> {
    Vec::new()
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{sorted, MonInfo, TouchDev};
    use crate::platform::{linux_command, rotation_linux};
    use serde_json::Value;
    use std::path::{Path, PathBuf};
    use std::{env, fs};

    #[derive(Clone, Copy)]
    enum Backend {
        KScreen,
        Hyprland,
        WlrRandr,
        Xrandr,
    }

    pub(super) fn enumerate() -> Vec<MonInfo> {
        let kde = rotation_linux::available();
        let backends = [
            kde.then_some(Backend::KScreen),
            env::var_os("HYPRLAND_INSTANCE_SIGNATURE").map(|_| Backend::Hyprland),
            env::var_os("WAYLAND_DISPLAY").map(|_| Backend::WlrRandr),
            (!kde).then_some(Backend::KScreen),
            Some(Backend::Xrandr),
        ];
        for backend in backends.into_iter().flatten() {
            let args: &[&str] = match backend {
                Backend::KScreen => &["kscreen-doctor", "-j"],
                Backend::Hyprland => &["hyprctl", "monitors", "-j"],
                Backend::WlrRandr => &["wlr-randr", "--json"],
                Backend::Xrandr => &["xrandr", "--listmonitors"],
            };
            let Ok(output) = linux_command("timeout")
                .args(["-k", "1", "3"])
                .args(args)
                .output()
            else {
                continue;
            };
            if output.status.success() {
                let monitors = backend.parse(&String::from_utf8_lossy(&output.stdout));
                if !monitors.is_empty() {
                    return monitors;
                }
            }
        }
        Vec::new()
    }

    impl Backend {
        fn parse(self, data: &str) -> Vec<MonInfo> {
            let mut monitors: Vec<MonInfo> = match self {
                Self::Xrandr => data.lines().filter_map(xrandr_monitor).collect(),
                _ => {
                    let json: Value = serde_json::from_str(data).unwrap_or_default();
                    let outputs = if matches!(self, Self::KScreen) {
                        &json["outputs"]
                    } else {
                        &json
                    };
                    let Some(outputs) = outputs.as_array() else {
                        return Vec::new();
                    };
                    outputs
                        .iter()
                        .filter_map(|o| self.json_monitor(o))
                        .collect()
                }
            };
            // Use the backend's first active output as the fallback primary,
            // before sorting into the order used by the monitor picker.
            let primary = monitors.iter().position(|m| m.primary).unwrap_or(0);
            for i in 0..monitors.len() {
                monitors[i].primary = i == primary;
                // Zero means an unmapped touchscreen. Some backends number
                // outputs from zero, and others provide no ID at all.
                let id = monitors[i].hmonitor;
                if id == 0 || monitors[..i].iter().any(|m| m.hmonitor == id) {
                    let mut fallback = i as isize + 1;
                    while monitors.iter().any(|m| m.hmonitor == fallback) {
                        fallback += 1;
                    }
                    monitors[i].hmonitor = fallback;
                }
            }
            sorted(monitors)
        }

        fn json_monitor(self, output: &Value) -> Option<MonInfo> {
            let (pos, size, primary) = match self {
                Self::KScreen => {
                    if !output["enabled"].as_bool()? {
                        return None;
                    }
                    // KScreen's size is already rotated and in physical pixels.
                    (&output["pos"], &output["size"], output["priority"] == 1)
                }
                Self::Hyprland => {
                    if output["disabled"] == true {
                        return None;
                    }
                    (output, output, output["focused"] == true)
                }
                Self::WlrRandr => {
                    if !output["enabled"].as_bool()? {
                        return None;
                    }
                    let mode = output
                        .get("current_mode")
                        .filter(|m| m.is_object())
                        .or_else(|| {
                            output["modes"]
                                .as_array()?
                                .iter()
                                .find(|m| m["current"] == true)
                        })?;
                    (&output["position"], mode, false)
                }
                Self::Xrandr => return None,
            };
            let number = |v: &Value| i32::try_from(v.as_i64()?).ok();
            let width = number(&size["width"])?;
            let height = number(&size["height"])?;
            let name = output["name"].as_str()?;
            if name.is_empty() || width <= 0 || height <= 0 {
                return None;
            }
            let id = output["id"]
                .as_u64()
                .and_then(|id| isize::try_from(id).ok());
            // Hyprland IDs start at zero. Shift the whole range so hotplug
            // of another display never changes the handle for output zero.
            let hmonitor = match self {
                Self::Hyprland => id.and_then(|id| id.checked_add(1)),
                _ => id,
            };
            Some(MonInfo {
                name: name.into(),
                left: number(&pos["x"])?,
                top: number(&pos["y"])?,
                width,
                height,
                primary,
                hmonitor: hmonitor.unwrap_or(0),
            })
        }
    }

    fn xrandr_monitor(line: &str) -> Option<MonInfo> {
        // 0: +*DP-1 2560/597x1440/336+0+0  DP-1
        let mut fields = line.split_whitespace();
        fields.next()?.strip_suffix(':')?.parse::<usize>().ok()?;
        let label = fields.next()?;
        let (w, rest) = fields.next()?.split_once('x')?;
        // Xwayland can report -1 for an unknown physical size. Its sign
        // belongs to the millimetres, not the first desktop coordinate.
        let offset_start = rest.find("/-").map_or(0, |i| i + 2);
        let (h, offsets) = rest.split_at(offset_start + rest[offset_start..].find(['+', '-'])?);
        let (x, y) = offsets.split_at(1 + offsets[1..].find(['+', '-'])?);
        let pixels = |part: &str| {
            part.split('/')
                .next()?
                .parse::<i32>()
                .ok()
                .filter(|n| *n > 0)
        };
        // A custom RandR monitor label can differ from its connector.
        let name = fields
            .next()
            .unwrap_or_else(|| label.trim_start_matches(['+', '*']));
        Some(MonInfo {
            name: name.into(),
            left: x.parse().ok()?,
            top: y.parse().ok()?,
            width: pixels(w)?,
            height: pixels(h)?,
            primary: label.starts_with('*') || label.starts_with("+*"),
            hmonitor: 0,
        })
    }

    // sysfs prints unsigned long words in hex, most significant word first.
    fn has_bit(mask: &str, bit: usize) -> bool {
        let bits = usize::BITS as usize;
        mask.split_ascii_whitespace()
            .rev()
            .nth(bit / bits)
            .and_then(|word| usize::from_str_radix(word, 16).ok())
            .is_some_and(|word| word & (1 << (bit % bits)) != 0)
    }

    fn touch_capabilities(keys: &str, abs: &str) -> bool {
        const BTN_TOUCH: usize = 0x14a;
        const BTN_TOOL_PEN: usize = 0x140;
        const ABS_MT_POSITION_X: usize = 0x35;
        has_bit(keys, BTN_TOUCH)
            && (!has_bit(keys, BTN_TOOL_PEN) || has_bit(abs, ABS_MT_POSITION_X))
    }

    pub(super) fn touchscreens(monitors: &[MonInfo]) -> Vec<TouchDev> {
        const INPUT_PROP_DIRECT: usize = 1;
        let Ok(entries) = fs::read_dir("/sys/class/input") else {
            return Vec::new();
        };
        let mut devices: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let event = entry.file_name();
                let id = event.to_str()?.strip_prefix("event")?.parse::<u32>().ok()?;
                let path = entry.path().join("device");
                let read = |file: &str| fs::read_to_string(path.join(file)).ok();
                if !has_bit(&read("properties")?, INPUT_PROP_DIRECT)
                    || !touch_capabilities(
                        &read("capabilities/key")?,
                        &read("capabilities/abs").unwrap_or_default(),
                    )
                {
                    return None;
                }
                let product = read("name").unwrap_or_default().trim().to_owned();
                let monitor = if !monitors.is_empty() && rotation_linux::available() {
                    kde_mapping(&path, &product, monitors).unwrap_or(0)
                } else {
                    0
                };
                Some(TouchDev {
                    device: isize::try_from(id).ok()?.checked_add(1)?,
                    kind: 3,
                    monitor,
                    max_contacts: 10,
                    product,
                })
            })
            .collect();
        devices.sort_by_key(|d| d.device);
        devices
    }

    // KWin keys the libinput section by decimal vendor/product ID and name.
    // Only trust an explicit assignment that resolves to an active connector.
    fn kde_mapping(path: &Path, product: &str, monitors: &[MonInfo]) -> Option<isize> {
        let id = |file: &str| {
            u16::from_str_radix(fs::read_to_string(path.join(file)).ok()?.trim(), 16).ok()
        };
        let section = format!(
            "[Libinput][{}][{}][{product}]",
            id("id/vendor")?,
            id("id/product")?
        );
        let dir = env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))?;
        let inputs = fs::read_to_string(dir.join("kcminputrc")).ok()?;
        let outputs = fs::read_to_string(dir.join("kwinoutputconfig.json")).unwrap_or_default();
        let name = kde_connector(&inputs, &section, &outputs)?;
        monitors.iter().find(|m| m.name == name).map(|m| m.hmonitor)
    }

    fn kde_connector(inputs: &str, section: &str, outputs: &str) -> Option<String> {
        let mut lines = inputs.lines().map(str::trim);
        lines.find(|line| *line == section)?;
        for line in lines.take_while(|line| !line.starts_with('[')) {
            if let Some(name) = line.strip_prefix("OutputName=") {
                return Some(name.to_string());
            }
            if let Some(uuid) = line.strip_prefix("OutputUuid=").filter(|id| !id.is_empty()) {
                let config: Value = serde_json::from_str(outputs).ok()?;
                let outputs = config.as_array()?.iter().find(|v| v["name"] == "outputs")?;
                let output = outputs["data"]
                    .as_array()?
                    .iter()
                    .find(|o| o["uuid"] == uuid)?;
                return Some(output["connectorName"].as_str()?.to_owned());
            }
        }
        None
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn kscreen_uses_priority_and_physical_rotated_size() {
            let monitors = Backend::KScreen.parse(r#"{"outputs":[
                {"id":5,"name":"DVI-1","enabled":false,"priority":1},
                {"id":0,"name":"HDMI-A-1","enabled":true,"priority":2,
                 "pos":{"x":0,"y":1440},"size":{"width":1080,"height":1920},"scale":1.5,"rotation":2},
                {"id":1,"name":"DP-1","enabled":true,"priority":1,
                 "pos":{"x":0,"y":0},"size":{"width":2560,"height":1440}}
            ]}"#);
            assert_eq!(monitors.len(), 2);
            assert_eq!(monitors[0].name, "DP-1");
            assert!(monitors[0].primary);
            assert_eq!(monitors[0].hmonitor, 1);
            let panel = &monitors[1];
            assert!(!panel.primary);
            assert_eq!(panel.name, "HDMI-A-1");
            assert_eq!((panel.left, panel.top), (0, 1440));
            assert_eq!((panel.width, panel.height), (1080, 1920));
            assert_ne!(panel.hmonitor, 0);
            assert_ne!(panel.hmonitor, monitors[0].hmonitor);
        }

        #[test]
        fn kscreen_skips_invalid_outputs_and_falls_back_to_first_active() {
            assert!(Backend::KScreen.parse("invalid").is_empty());
            assert!(Backend::KScreen
                .parse(r#"{"outputs":[{"enabled":false}]}"#)
                .is_empty());
            let monitors = Backend::KScreen.parse(
                r#"{"outputs":[
                {"name":"off","enabled":true,"pos":{"x":0,"y":0},"size":{"width":0,"height":0}},
                {"name":"B","enabled":true,"pos":{"x":900,"y":0},"size":{"width":800,"height":600}},
                {"name":"A","enabled":true,"pos":{"x":0,"y":0},"size":{"width":900,"height":600}}
            ]}"#,
            );
            assert_eq!(monitors.len(), 2);
            assert_eq!(monitors[1].name, "B");
            assert!(monitors[1].primary);
            assert!(!monitors[0].primary);
        }

        #[test]
        fn hyprland_prefers_focused_and_keeps_ids_distinct() {
            let monitors = Backend::Hyprland.parse(r#"[
                {"id":0,"name":"HDMI-A-1","x":-1920,"y":12,"width":1920,"height":1080,"focused":false},
                {"id":1,"name":"DP-1","x":0,"y":0,"width":2560,"height":1440,"focused":true}
            ]"#);
            assert_eq!(monitors.len(), 2);
            assert_eq!(monitors[0].name, "HDMI-A-1");
            assert_eq!((monitors[0].left, monitors[0].top), (-1920, 12));
            assert!(!monitors[0].primary);
            assert!(monitors[1].primary);
            assert_ne!(monitors[0].hmonitor, 0);
            assert_ne!(monitors[0].hmonitor, monitors[1].hmonitor);
            let single = Backend::Hyprland.parse(
                r#"[
                {"id":0,"name":"HDMI-A-1","x":0,"y":0,"width":1920,"height":1080}
            ]"#,
            );
            assert!(single[0].primary);
            assert_eq!(single[0].hmonitor, monitors[0].hmonitor);
        }

        #[test]
        fn wlr_randr_uses_only_enabled_outputs_and_current_modes() {
            let monitors = Backend::WlrRandr.parse(
                r#"[
                {"name":"DP-3","enabled":false},
                {"name":"DP-1","enabled":true,"position":{"x":1280,"y":0},
                 "modes":[{"width":3840,"height":2160,"current":false},
                          {"width":2560,"height":1440,"current":true}]},
                {"name":"DP-2","enabled":true,"position":{"x":0,"y":240},
                 "current_mode":{"width":1280,"height":960}}
            ]"#,
            );
            assert_eq!(monitors.len(), 2);
            assert_eq!(monitors[0].name, "DP-2");
            assert_eq!((monitors[0].left, monitors[0].top), (0, 240));
            assert!(!monitors[0].primary);
            assert!(monitors[1].primary);
            assert_eq!((monitors[1].width, monitors[1].height), (2560, 1440));
        }

        #[test]
        fn xrandr_parses_primary_geometry_and_connectors() {
            let monitors = Backend::Xrandr.parse(
                "Monitors: 2
                0: +*DP-1 2560/597x1440/336+0+0  DP-1
                1: +Panel 1920/309x1080/174-1920+160  HDMI-A-1",
            );
            assert_eq!(monitors.len(), 2);
            let panel = &monitors[0];
            assert_eq!(panel.name, "HDMI-A-1");
            assert_eq!((panel.left, panel.top), (-1920, 160));
            assert_eq!((panel.width, panel.height), (1920, 1080));
            assert!(!panel.primary);
            assert!(monitors[1].primary);
            assert_eq!(monitors[1].name, "DP-1");
            assert_eq!((monitors[1].width, monitors[1].height), (2560, 1440));
        }

        #[test]
        fn xrandr_accepts_unknown_physical_dimensions() {
            let panel = xrandr_monitor("1: +Virtual-1 1280/-1x720/-1+1280+0  Virtual-1").unwrap();
            assert_eq!((panel.left, panel.top), (1280, 0));
            assert_eq!((panel.width, panel.height), (1280, 720));
        }

        #[test]
        fn sysfs_capabilities_use_native_words_and_exclude_pens() {
            assert!(has_bit("2\n", 1));
            assert!(!has_bit("1", 1));
            assert!(!has_bit("bad-hex", 1));
            let (touch, pen, mt) = if usize::BITS == 64 {
                ("400 0 0 0 0 0", "401 0 0 0 0 0", "20000000000000")
            } else {
                (
                    "400 0 0 0 0 0 0 0 0 0 0",
                    "401 0 0 0 0 0 0 0 0 0 0",
                    "200000 0",
                )
            };
            assert!(has_bit(touch, 330));
            assert!(!has_bit(touch, 320));
            assert!(touch_capabilities(touch, "0"));
            assert!(!touch_capabilities("400", mt));
            assert!(!touch_capabilities(pen, "3"));
            assert!(touch_capabilities(pen, mt));
        }

        #[test]
        fn kde_mapping_stays_in_the_matching_device_section() {
            let inputs =
                "[Libinput][1][2][Panel]\nOutputUuid=abc\n[Libinput][3][4][Other]\nOutputName=DP-2";
            let outputs =
                r#"[{"name":"outputs","data":[{"uuid":"abc","connectorName":"HDMI-A-1"}]}]"#;
            let section = "[Libinput][1][2][Panel]";
            assert_eq!(
                kde_connector(inputs, section, outputs).as_deref(),
                Some("HDMI-A-1")
            );
            assert_eq!(kde_connector(inputs, section, "[]"), None);
            assert_eq!(
                kde_connector(inputs, "[Libinput][3][4][Other]", "").as_deref(),
                Some("DP-2")
            );
            assert_eq!(
                kde_connector(inputs, "[Libinput][1][3][Panel]", outputs),
                None
            );
        }
    }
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
            name: String::new(),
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
            name: String::new(),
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

    #[cfg(target_os = "linux")]
    #[test]
    fn unmapped_touch_uses_only_secondary_or_waits_for_a_pick() {
        let mut snap = Snapshot {
            monitors: vec![mon(true, 1), mon(false, 2)],
            devices: vec![touch(0)],
            sys_max_touches: 10,
            sys_digitizer: 0,
            chosen: None,
            reason: String::new(),
        };
        snap.decide(None, false, None);
        assert_eq!(snap.chosen, Some(mon(false, 2)));
        assert!(snap.report().contains("unmapped to a specific display"));
        assert!(!snap.reason.contains("(primary)"));
        snap.monitors.push(mon(false, 3));
        snap.decide(None, false, None);
        assert_eq!(snap.chosen, None);
        assert!(snap
            .reason
            .contains("pick the subscreen monitor in Settings"));
        snap.decide(Some(1), false, None);
        assert_eq!(snap.chosen, Some(mon(false, 3)));
    }

    #[test]
    fn monitor_options_show_connector_when_known_and_only_tag_mapped_touch() {
        let mut panel = mon(false, 2);
        panel.name = "HDMI-A-1".into();
        let mut snap = Snapshot {
            monitors: vec![mon(true, 1), panel, mon(false, 3)],
            devices: vec![touch(2)],
            sys_max_touches: 10,
            sys_digitizer: 0,
            chosen: None,
            reason: String::new(),
        };
        assert_eq!(
            snap.monitor_options(),
            [
                "Auto (detect touchscreen)",
                "1: HDMI-A-1 (1920×1080) — touch",
                "2: 1920×1080",
            ]
        );
        let original = snap.signature();
        snap.monitors[1].name.clear();
        assert_ne!(snap.signature(), original);
        assert_eq!(snap.monitor_options()[1], "1: 1920×1080 — touch");
        snap.devices.clear();
        assert_eq!(snap.monitor_options()[1], "1: 1920×1080");
    }
}
