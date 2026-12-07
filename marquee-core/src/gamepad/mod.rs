use crate::config::ControllerProfile;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub enum DeviceEvent {
    Connected { id: String, name: String },
    Disconnected { id: String, name: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    NavLeft,
    NavRight,
    NavUp,
    NavDown,
    PageLeft,
    PageRight,
    Launch,
    Back,
    Settings,
    Controls,
    Stats,
    Config,
    Edit,
    Folder,
    MoveLeft,
    MoveRight,
    Search,
    Fullscreen,
    /// Pick or drop the focused game for a bulk action.
    Select,
    Favorite,
    /// Remove the picked games, or the focused one (after a confirmation).
    Remove,
}

pub fn action_by_name(name: &str) -> Option<Action> {
    use Action::*;
    Some(match name {
        "nav-left" => NavLeft,
        "nav-right" => NavRight,
        "nav-up" => NavUp,
        "nav-down" => NavDown,
        "page-left" => PageLeft,
        "page-right" => PageRight,
        "launch" => Launch,
        "config" => Config,
        "edit" => Edit,
        "folder" => Folder,
        "move-left" => MoveLeft,
        "move-right" => MoveRight,
        "settings" => Settings,
        "controls" => Controls,
        "stats" => Stats,
        "search" => Search,
        "fullscreen" => Fullscreen,
        "select" => Select,
        "favorite" => Favorite,
        "remove" => Remove,
        "back" => Back,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
enum Bind {
    None,
    Button(usize),
    AxisPos(usize),
    AxisNeg(usize),
}

#[derive(Clone, Default, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub buttons: Vec<bool>,
    pub axes: Vec<f64>,
}

#[derive(Default)]
pub struct Shared {
    /// Behind an `Arc` so the input thread takes a reference per tick, not a copy.
    pub profiles: Arc<[Profile]>,
    pub capture: Option<String>,
    pub captured: Option<String>,
    pub devices: Vec<Device>,
    pub reprime: bool,
    /// Monotonic ms of the last controls-panel poll. The input thread only builds and
    /// publishes the (allocating) device snapshot when a poll is recent or a capture is
    /// active — otherwise nothing reads `devices` and the work is pure idle CPU burn.
    pub poll_at_ms: u64,
    /// The connected controllers, (id, name), in handle order. Republished
    /// only when one comes or goes.
    pub connected: Vec<(String, String)>,
}

/// Monotonic milliseconds from a fixed process-start instant, shared across threads.
pub fn mono_ms() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// `mono_ms()` + 1 at the last action a controller produced; 0 = none yet.
static LAST_ACTIVITY: AtomicU64 = AtomicU64::new(0);

fn note_activity() {
    LAST_ACTIVITY.store(mono_ms().saturating_add(1), Ordering::Relaxed);
}

/// How long since a controller last produced an action, if one ever has.
/// Raw-HID pads never reset the system's idle clock (`GetLastInputInfo`), so
/// attract mode and the display timeout need this as well.
pub fn since_last_activity() -> Option<Duration> {
    let at = LAST_ACTIVITY.load(Ordering::Relaxed).checked_sub(1)?;
    Some(Duration::from_millis(mono_ms().saturating_sub(at)))
}

/// A poll within this window keeps the device snapshot flowing; the controls panel polls
/// roughly every 80 ms, so this comfortably spans the gaps plus jitter.
const POLL_FRESH_MS: u64 = 250;

fn parse_bind(s: &str) -> Bind {
    let s = s.trim();
    if let Some(n) = s.strip_prefix('b') {
        if let Ok(i) = n.parse() {
            return Bind::Button(i);
        }
    } else if let Some(rest) = s.strip_prefix('a') {
        if let Some(idx) = rest.strip_suffix('+') {
            if let Ok(i) = idx.parse() {
                return Bind::AxisPos(i);
            }
        } else if let Some(idx) = rest.strip_suffix('-') {
            if let Ok(i) = idx.parse() {
                return Bind::AxisNeg(i);
            }
        }
    }
    Bind::None
}

/// Where an action came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Origin {
    /// The pad's profile id; `None` for the keyboard.
    pub pad: Option<Arc<str>>,
    /// Both nav-up and nav-down are bound, so panels can move focus with
    /// those and give left/right to the focused control's value. Without
    /// them, left/right walk the list.
    pub vertical: bool,
}

impl Origin {
    pub fn keyboard(vertical: bool) -> Self {
        Self {
            pad: None,
            vertical,
        }
    }
}

#[derive(Clone)]
pub struct Profile {
    id: Arc<str>,
    relative_axis: bool,
    edge_binds: [Bind; EDGE.len()],
    nav_left: Bind,
    nav_right: Bind,
    nav_up: Bind,
    nav_down: Bind,
}

impl Profile {
    fn from_pairs<'a>(
        id: Arc<str>,
        relative_axis: bool,
        pairs: impl Iterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let mut p = Self {
            id,
            relative_axis,
            edge_binds: [Bind::None; EDGE.len()],
            nav_left: Bind::None,
            nav_right: Bind::None,
            nav_up: Bind::None,
            nav_down: Bind::None,
        };
        for (k, v) in pairs {
            let b = parse_bind(v);
            match k {
                "nav-left" => p.nav_left = b,
                "nav-right" => p.nav_right = b,
                "nav-up" => p.nav_up = b,
                "nav-down" => p.nav_down = b,
                _ => {
                    if let Some(slot) = EDGE.iter().position(|&(name, _)| name == k) {
                        p.edge_binds[slot] = b;
                    }
                }
            }
        }
        p
    }

    fn origin(&self) -> Origin {
        Origin {
            pad: Some(self.id.clone()),
            vertical: !matches!(self.nav_up, Bind::None) && !matches!(self.nav_down, Bind::None),
        }
    }
}

pub fn parse_profiles(profiles: &[ControllerProfile]) -> Arc<[Profile]> {
    profiles
        .iter()
        .map(|c| {
            Profile::from_pairs(
                c.id.as_str().into(),
                c.relative_axis,
                c.bindings.iter().map(|(k, v)| (k.as_str(), v.as_str())),
            )
        })
        .collect::<Vec<_>>()
        .into()
}

const DEADZONE: f64 = 0.45;
const STEP: f64 = 0.15;

/// Start the input thread. `paused` says whether a game has the screen (it
/// runs and the launcher isn't the foreground window): nothing would act on
/// controller input then, so reports are dropped unparsed. Arcade controllers
/// report at up to 1 kHz, for the whole session.
pub fn start(
    shared: Arc<Mutex<Shared>>,
    paused: impl Fn() -> bool + Send + 'static,
    on_action: impl Fn(Action, Origin) + Send + 'static,
    on_device: impl Fn(DeviceEvent) + Send + 'static,
) {
    let on_action = move |a, o| {
        note_activity();
        on_action(a, o);
    };
    std::thread::spawn(move || run(shared, paused, on_action, on_device));
}

/// How often the input thread drains (and drops) reports while paused.
#[cfg(any(windows, target_os = "linux"))]
const PAUSED_TICK: Duration = Duration::from_millis(100);

/// Idle wait cap (keeps the controls panel's first snapshot prompt alive after
/// it opens, and checks `paused()` periodically).
#[cfg(any(windows, target_os = "linux"))]
const IDLE_TICK: Duration = Duration::from_millis(250);

/// Maximum wait slice while a nav direction is held or settling after resume.
#[cfg(any(windows, target_os = "linux"))]
const HELD_TICK: Duration = Duration::from_millis(16);

/// After a pause, how long to wait for a device's first fresh report before
/// trusting the state it had when the pause began. A pad that reports
/// continuously answers within a millisecond; one that only reports on change
/// sends nothing until something moves, so its old state still stands.
const RESUME_WAIT: Duration = Duration::from_millis(200);

#[cfg(any(windows, target_os = "linux"))]
trait DeviceState {
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    fn buttons(&self) -> &[bool];
    fn axes(&self) -> &[f64];
    fn reports(&self) -> u64;
}

#[cfg(any(windows, target_os = "linux"))]
trait Backend {
    type Dev: DeviceState;

    fn drain(
        &mut self,
        open: &mut HashMap<usize, Self::Dev>,
        on_device: &impl Fn(DeviceEvent),
        parse: bool,
    );

    fn wait(&mut self, open: &HashMap<usize, Self::Dev>, timeout: Duration, held: bool);

    fn set_paused(
        &mut self,
        _paused: bool,
        _open: &mut HashMap<usize, Self::Dev>,
        _on_device: &impl Fn(DeviceEvent),
    ) {
    }
}

/// Compute the wait timeout for the next tick and whether any device has an
/// active autorepeat or resume deadline.
#[cfg(any(windows, target_os = "linux"))]
fn wait_timeout(navs: &HashMap<usize, NavState>, now: Instant) -> (Duration, bool) {
    match navs
        .values()
        .filter_map(NavState::next_repeat_deadline)
        .min()
    {
        Some(at) => (at.saturating_duration_since(now).min(HELD_TICK), true),
        None => (IDLE_TICK, false),
    }
}

#[cfg(any(windows, target_os = "linux"))]
fn run_loop<B: Backend>(
    mut backend: B,
    mut open: HashMap<usize, B::Dev>,
    shared: Arc<Mutex<Shared>>,
    paused: impl Fn() -> bool,
    on_action: impl Fn(Action, Origin),
    on_device: impl Fn(DeviceEvent),
) {
    // One NavState per connected device that has a profile, keyed by handle:
    // every bound controller navigates, each with its own edges and repeat.
    let mut navs: HashMap<usize, NavState> = HashMap::new();
    let mut capture = Capture::default();
    let mut was_paused = false;
    let mut published: Option<Vec<usize>> = None;

    loop {
        let is_paused = paused();
        if is_paused != was_paused {
            backend.set_paused(is_paused, &mut open, &on_device);
        }
        backend.drain(&mut open, &on_device, !is_paused);
        navs.retain(|h, _| open.contains_key(h));
        let topology_changed = published
            .as_ref()
            .is_none_or(|p| p.len() != open.len() || p.iter().any(|h| !open.contains_key(h)));
        if topology_changed {
            let mut handles: Vec<usize> = open.keys().copied().collect();
            handles.sort_unstable();
            let list = handles
                .iter()
                .map(|h| (open[h].id().to_string(), open[h].name().to_string()))
                .collect();
            shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .connected = list;
            published = Some(handles);
        }
        if is_paused {
            was_paused = true;
            std::thread::sleep(PAUSED_TICK);
            continue;
        }
        if was_paused {
            was_paused = false;
            // The device state is from before the game: re-prime from each
            // device's next report, so a button held across the switch back
            // isn't an edge. And the session itself was activity: attract and
            // the display timeout count from its end, not the press that began it.
            let now = Instant::now();
            for (h, nav) in &mut navs {
                nav.resume(open[h].reports(), now);
            }
            note_activity();
        }

        // One lock per tick: read capture state, take the profiles (an `Arc`, no
        // copy) and decide whether anything is listening for the device snapshot
        // (controls panel polling recently, or a capture in progress).
        let (capture_id, want_publish, profiles, reprime) = {
            let mut s = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let fresh = mono_ms().saturating_sub(s.poll_at_ms) < POLL_FRESH_MS;
            let capturing = s.capture.is_some();
            // A capture consumes the pad as input; the reprime it leaves behind
            // is for after it ends, so don't spend it while it runs.
            let reprime = !capturing && std::mem::take(&mut s.reprime);
            (
                s.capture.clone(),
                fresh || capturing,
                s.profiles.clone(),
                reprime,
            )
        };

        if let Some(cap_id) = &capture_id {
            let devs = open
                .iter()
                .map(|(h, d)| (*h, d.id(), d.buttons(), d.axes()));
            if let Some(input) = capture.step(cap_id, devs) {
                let mut s = shared
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                s.captured = Some(input);
                s.capture = None;
                s.reprime = true;
            }
        } else {
            capture.reset();
        }
        {
            for (h, dev) in &open {
                // A controller being captured answers the capture, not nav;
                // the others keep navigating (Back on one dismisses a capture
                // nobody can finish). Its state starts afresh after.
                if capture_id.as_deref() == Some(dev.id()) {
                    navs.remove(h);
                    continue;
                }
                let Some(profile) = profiles.iter().find(|p| &*p.id == dev.id()) else {
                    navs.remove(h);
                    continue;
                };
                let now = Instant::now();
                let nav = navs.entry(*h).or_insert_with(|| {
                    // First sight (just connected, or just bound): the state is
                    // a baseline, never an edge, and may not have been read yet.
                    let mut nav = NavState::default();
                    nav.prime(profile, dev.buttons(), dev.axes(), now);
                    nav.resume(dev.reports(), now);
                    nav
                });
                if reprime {
                    nav.prime(profile, dev.buttons(), dev.axes(), now);
                } else if nav.settle(profile, dev.buttons(), dev.axes(), dev.reports(), now) {
                    let emit = |a| on_action(a, profile.origin());
                    nav.translate(profile, dev.buttons(), dev.axes(), now, &emit);
                }
            }
        }

        // Only the controls panel reads `devices`; skip the snapshot allocation + publish
        // entirely while it's closed (the common case).
        if want_publish {
            let mut ids: Vec<usize> = open.keys().copied().collect();
            ids.sort_unstable();
            let devices: Vec<Device> = ids
                .iter()
                .map(|h| {
                    let d = &open[h];
                    Device {
                        id: d.id().to_string(),
                        name: d.name().to_string(),
                        buttons: d.buttons().to_vec(),
                        axes: d.axes().to_vec(),
                    }
                })
                .collect();
            shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .devices = devices;
        }
        // Idle: block in the kernel until raw input or a short cap (keeps the controls
        // panel's first snapshot prompt alive after it opens). Held direction: cap wait
        // to a short tick so autorepeat keeps firing even for pads that only report on
        // state *change* — those produce no wake between the down and up edges.
        let (timeout, held) = wait_timeout(&navs, Instant::now());
        backend.wait(&open, timeout, held);
    }
}

#[cfg(windows)]
impl DeviceState for hid::HidDev {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn buttons(&self) -> &[bool] {
        &self.buttons
    }
    fn axes(&self) -> &[f64] {
        &self.axes
    }
    fn reports(&self) -> u64 {
        self.reports
    }
}

#[cfg(windows)]
struct WindowsBackend(hid::RawInputWindow);

#[cfg(windows)]
impl Backend for WindowsBackend {
    type Dev = hid::HidDev;

    fn drain(
        &mut self,
        open: &mut HashMap<usize, Self::Dev>,
        on_device: &impl Fn(DeviceEvent),
        parse: bool,
    ) {
        self.0.drain(open, on_device, parse);
    }

    fn wait(&mut self, _open: &HashMap<usize, Self::Dev>, timeout: Duration, _held: bool) {
        self.0.wait_message(timeout);
    }

    fn set_paused(
        &mut self,
        paused: bool,
        open: &mut HashMap<usize, Self::Dev>,
        on_device: &impl Fn(DeviceEvent),
    ) {
        self.0.set_sink(!paused);
        if !paused {
            hid::sync_existing(open, on_device);
        }
    }
}

#[cfg(windows)]
fn run(
    shared: Arc<Mutex<Shared>>,
    paused: impl Fn() -> bool,
    on_action: impl Fn(Action, Origin),
    on_device: impl Fn(DeviceEvent),
) {
    let window = match hid::RawInputWindow::create() {
        Some(w) => w,
        None => {
            log::warn!("gamepad: failed to create RawInput window; controller input disabled");
            return;
        }
    };

    let mut open: HashMap<usize, hid::HidDev> = HashMap::new();
    hid::enumerate_existing(&mut open);
    run_loop(
        WindowsBackend(window),
        open,
        shared,
        paused,
        on_action,
        on_device,
    );
}

#[cfg(target_os = "linux")]
impl DeviceState for linux::JsDev {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn buttons(&self) -> &[bool] {
        &self.buttons
    }
    fn axes(&self) -> &[f64] {
        &self.axes
    }
    fn reports(&self) -> u64 {
        self.reports
    }
}

#[cfg(target_os = "linux")]
impl Backend for linux::LinuxInput {
    type Dev = linux::JsDev;

    fn drain(
        &mut self,
        open: &mut HashMap<usize, Self::Dev>,
        on_device: &impl Fn(DeviceEvent),
        parse: bool,
    ) {
        linux::LinuxInput::drain(self, open, on_device, parse);
    }

    fn wait(&mut self, open: &HashMap<usize, Self::Dev>, timeout: Duration, _held: bool) {
        self.poll(open, timeout);
    }
}

#[cfg(target_os = "linux")]
fn run(
    shared: Arc<Mutex<Shared>>,
    paused: impl Fn() -> bool,
    on_action: impl Fn(Action, Origin),
    on_device: impl Fn(DeviceEvent),
) {
    let mut input = linux::LinuxInput::new();
    let mut open: HashMap<usize, linux::JsDev> = HashMap::new();
    input.enumerate_existing(&mut open);
    run_loop(input, open, shared, paused, on_action, on_device);
}

/// Binding a control: watches every connected device with the profile's id
/// (two identical pads share one) for the first new press or a committed axis
/// sweep, against each device's state when the capture began.
#[derive(Default)]
struct Capture {
    /// The profile id being captured for; `None` between captures.
    id: Option<String>,
    /// Per device handle: buttons and axes when last looked at, and the axis
    /// travel accumulated since the capture began.
    seen: HashMap<usize, CaptureBase>,
}

struct CaptureBase {
    buttons: Vec<bool>,
    axes: Vec<f64>,
    acc: HashMap<usize, f64>,
}

impl Capture {
    fn reset(&mut self) {
        self.id = None;
        self.seen.clear();
    }

    /// One tick of a capture for `id` over `(handle, id, buttons, axes)`. The
    /// first tick of a new capture (and the first sight of a device during
    /// one) only records the baseline.
    fn step<'a>(
        &mut self,
        id: &str,
        devices: impl Iterator<Item = (usize, &'a str, &'a [bool], &'a [f64])>,
    ) -> Option<String> {
        if self.id.as_deref() != Some(id) {
            self.reset();
            self.id = Some(id.to_string());
        }
        let mut found = None;
        let mut live = Vec::new();
        for (h, dev_id, buttons, axes) in devices {
            if dev_id != id {
                continue;
            }
            live.push(h);
            match self.seen.entry(h) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(CaptureBase {
                        buttons: buttons.to_vec(),
                        axes: axes.to_vec(),
                        acc: HashMap::new(),
                    });
                }
                std::collections::hash_map::Entry::Occupied(e) => {
                    let b = e.into_mut();
                    if found.is_none() {
                        found = detect_capture(buttons, axes, &b.buttons, &b.axes, &mut b.acc);
                    }
                    b.buttons.clear();
                    b.buttons.extend_from_slice(buttons);
                    b.axes.clear();
                    b.axes.extend_from_slice(axes);
                }
            }
        }
        self.seen.retain(|h, _| live.contains(h));
        found
    }
}

fn detect_capture(
    buttons: &[bool],
    axes: &[f64],
    last_buttons: &[bool],
    last_axes: &[f64],
    acc: &mut HashMap<usize, f64>,
) -> Option<String> {
    for (i, &pressed) in buttons.iter().enumerate() {
        if pressed && !last_buttons.get(i).copied().unwrap_or(false) {
            return Some(format!("b{i}"));
        }
    }
    const COMMIT: f64 = 0.5;
    let mut best: i32 = -1;
    let mut best_mag = COMMIT;
    for (i, &v) in axes.iter().enumerate() {
        let lv = last_axes.get(i).copied().unwrap_or(v);
        let mut d = v - lv;
        if d > 1.0 {
            d -= 2.0;
        } else if d < -1.0 {
            d += 2.0;
        }
        let a = acc.entry(i).or_insert(0.0);
        *a += d;
        if a.abs() >= best_mag {
            best_mag = a.abs();
            best = i as i32;
        }
    }
    if best < 0 {
        return None;
    }
    let neg = acc.get(&(best as usize)).copied().unwrap_or(0.0) < 0.0;
    Some(format!("a{best}{}", if neg { "-" } else { "+" }))
}

pub fn friendly(id: &str) -> String {
    id.split('(').next().unwrap_or(id).trim().to_string()
}

const EDGE: [(&str, Action); 17] = [
    ("launch", Action::Launch),
    ("back", Action::Back),
    ("settings", Action::Settings),
    ("controls", Action::Controls),
    ("stats", Action::Stats),
    ("config", Action::Config),
    ("edit", Action::Edit),
    ("folder", Action::Folder),
    ("page-left", Action::PageLeft),
    ("page-right", Action::PageRight),
    ("move-left", Action::MoveLeft),
    ("move-right", Action::MoveRight),
    ("search", Action::Search),
    ("fullscreen", Action::Fullscreen),
    ("select", Action::Select),
    ("favorite", Action::Favorite),
    ("remove", Action::Remove),
];

fn turntable_axis(nl: Bind) -> Option<(usize, bool)> {
    match nl {
        Bind::AxisPos(i) => Some((i, false)),
        Bind::AxisNeg(i) => Some((i, true)),
        _ => None,
    }
}

/// Autorepeat for one held pair of directions (left/right, or up/down).
struct Repeat {
    /// -1, 0 or +1: the direction stepping now.
    dir: i32,
    /// The direction held when last primed: it does nothing (no first step,
    /// no repeat) until it's let go.
    held_at_prime: i32,
    at: Instant,
    interval: Duration,
}

const REPEAT_FIRST: Duration = Duration::from_millis(300);
const REPEAT_ACCEL: Duration = Duration::from_millis(26);
const REPEAT_MIN: Duration = Duration::from_millis(80);

impl Repeat {
    fn new() -> Self {
        Self {
            dir: 0,
            held_at_prime: 0,
            at: Instant::now(),
            interval: REPEAT_FIRST,
        }
    }

    /// Whether `want` (-1/0/+1) steps this tick: on the press, then after
    /// 300 ms, then faster down to every 80 ms.
    fn tick(&mut self, mut want: i32, now: Instant) -> bool {
        if want != self.held_at_prime {
            self.held_at_prime = 0;
        } else if want != 0 {
            want = 0;
        }
        if want == 0 {
            self.dir = 0;
            false
        } else if self.dir != want {
            self.dir = want;
            self.interval = REPEAT_FIRST;
            self.at = now + self.interval;
            true
        } else if now >= self.at {
            self.interval = self.interval.saturating_sub(REPEAT_ACCEL).max(REPEAT_MIN);
            self.at = now + self.interval;
            true
        } else {
            false
        }
    }

    fn prime(&mut self, held: i32, now: Instant) {
        self.held_at_prime = held;
        self.dir = 0;
        self.interval = REPEAT_FIRST;
        self.at = now + self.interval;
    }

    fn deadline(&self) -> Option<Instant> {
        (self.dir != 0).then_some(self.at)
    }
}

/// -1 while `neg` is held, +1 while `pos` is (and `neg` isn't), else 0.
fn held(neg: Bind, pos: Bind, buttons: &[bool], axes: &[f64]) -> i32 {
    if bind_active(neg, buttons, axes) {
        -1
    } else if bind_active(pos, buttons, axes) {
        1
    } else {
        0
    }
}

struct NavState {
    prev: [bool; EDGE.len()],
    horizontal: Repeat,
    vertical: Repeat,
    axis_accum: f64,
    last_axis: f64,
    /// Waiting out a pause in parsing; see `resume`.
    resume: Option<Resume>,
}

struct Resume {
    /// The device's report count when the wait began.
    reports: u64,
    until: Instant,
    /// The wait ran out and the standing state was primed from.
    primed: bool,
}

impl Default for NavState {
    fn default() -> Self {
        Self {
            prev: [false; EDGE.len()],
            horizontal: Repeat::new(),
            vertical: Repeat::new(),
            axis_accum: 0.0,
            last_axis: 0.0,
            resume: None,
        }
    }
}

impl NavState {
    fn translate(
        &mut self,
        profile: &Profile,
        buttons: &[bool],
        axes: &[f64],
        now: Instant,
        on_action: &impl Fn(Action),
    ) {
        for (i, &(_, action)) in EDGE.iter().enumerate() {
            let active = bind_active(profile.edge_binds[i], buttons, axes);
            if active && !self.prev[i] {
                on_action(action);
            }
            self.prev[i] = active;
        }

        if let Some((idx, left_neg)) = self.turntable(profile) {
            let v = axes.get(idx).copied().unwrap_or(0.0);
            let mut d = v - self.last_axis;
            if d > 1.0 {
                d -= 2.0;
            } else if d < -1.0 {
                d += 2.0;
            }
            if d.abs() > 0.003 {
                self.axis_accum += d;
            }
            self.last_axis = v;
            let mut guard = 0;
            while self.axis_accum.abs() >= STEP && guard < 30 {
                let motion = if self.axis_accum > 0.0 { 1.0 } else { -1.0 };
                self.axis_accum -= motion * STEP;
                let go_left = (motion < 0.0) == left_neg;
                on_action(if go_left {
                    Action::NavLeft
                } else {
                    Action::NavRight
                });
                guard += 1;
            }
            self.horizontal.dir = 0;
        } else {
            let want = held(profile.nav_left, profile.nav_right, buttons, axes);
            if self.horizontal.tick(want, now) {
                on_action(if want < 0 {
                    Action::NavLeft
                } else {
                    Action::NavRight
                });
            }
            self.axis_accum = 0.0;
        }

        let want = held(profile.nav_up, profile.nav_down, buttons, axes);
        if self.vertical.tick(want, now) {
            on_action(if want < 0 {
                Action::NavUp
            } else {
                Action::NavDown
            });
        }
    }

    /// The nav-left axis, when the profile reads it as a turntable.
    fn turntable(&self, profile: &Profile) -> Option<(usize, bool)> {
        profile
            .relative_axis
            .then(|| turntable_axis(profile.nav_left))
            .flatten()
    }

    /// The next moment `translate` must run without new input: the autorepeat
    /// deadline while a nav direction is held, or the end of a resume wait.
    /// `None` when purely event-driven.
    fn next_repeat_deadline(&self) -> Option<Instant> {
        match &self.resume {
            Some(r) if !r.primed => Some(r.until),
            _ => match (self.horizontal.deadline(), self.vertical.deadline()) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            },
        }
    }

    fn prime(&mut self, profile: &Profile, buttons: &[bool], axes: &[f64], now: Instant) {
        for (i, &bind) in profile.edge_binds.iter().enumerate() {
            self.prev[i] = bind_active(bind, buttons, axes);
        }
        if let Some((idx, _)) = self.turntable(profile) {
            self.last_axis = axes.get(idx).copied().unwrap_or(0.0);
            self.horizontal.prime(0, now);
        } else {
            self.horizontal.prime(
                held(profile.nav_left, profile.nav_right, buttons, axes),
                now,
            );
        }
        self.vertical
            .prime(held(profile.nav_up, profile.nav_down, buttons, axes), now);
        self.axis_accum = 0.0;
    }

    /// The device's state may be stale (parsing was paused, or it was never
    /// read): hold off until a report newer than `reports` arrives, then prime
    /// from it. See `settle`.
    fn resume(&mut self, reports: u64, now: Instant) {
        self.resume = Some(Resume {
            reports,
            until: now + RESUME_WAIT,
            primed: false,
        });
    }

    /// Whether `translate` may run this tick, priming first where a resume
    /// calls for it. A fresh report primes and is consumed. No report within
    /// `RESUME_WAIT` (a pad that only reports on change, with nothing moving)
    /// primes from the state as it stands, and the next report then only
    /// re-seats the turntable, whose old position would read as a spin.
    fn settle(
        &mut self,
        profile: &Profile,
        buttons: &[bool],
        axes: &[f64],
        reports: u64,
        now: Instant,
    ) -> bool {
        let Some(r) = &mut self.resume else {
            return true;
        };
        if reports != r.reports {
            let primed = r.primed;
            self.resume = None;
            if !primed {
                self.prime(profile, buttons, axes, now);
                return false;
            }
            if let Some((idx, _)) = self.turntable(profile) {
                self.last_axis = axes.get(idx).copied().unwrap_or(0.0);
                self.axis_accum = 0.0;
            }
            return true;
        }
        if !r.primed && now >= r.until {
            r.primed = true;
            self.prime(profile, buttons, axes, now);
        }
        self.resume.as_ref().is_some_and(|r| r.primed)
    }
}

fn bind_active(b: Bind, buttons: &[bool], axes: &[f64]) -> bool {
    match b {
        Bind::None => false,
        Bind::Button(i) => buttons.get(i).copied().unwrap_or(false),
        Bind::AxisPos(i) => axes.get(i).copied().unwrap_or(0.0) > DEADZONE,
        Bind::AxisNeg(i) => axes.get(i).copied().unwrap_or(0.0) < -DEADZONE,
    }
}

#[cfg(windows)]
mod hid;
mod linux;

#[cfg(not(any(windows, target_os = "linux")))]
fn run(
    shared: Arc<Mutex<Shared>>,
    paused: impl Fn() -> bool,
    on_action: impl Fn(Action, Origin),
    on_device: impl Fn(DeviceEvent),
) {
    let _ = (shared, paused, on_action, on_device);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn profile(relative: bool, binds: &[(&str, &str)]) -> Profile {
        Profile::from_pairs("pad".into(), relative, binds.iter().copied())
    }

    /// Runs `translate` and returns what it fired.
    fn run(
        nav: &mut NavState,
        p: &Profile,
        buttons: &[bool],
        axes: &[f64],
        now: Instant,
    ) -> Vec<Action> {
        let out = RefCell::new(Vec::new());
        nav.translate(p, buttons, axes, now, &|a| out.borrow_mut().push(a));
        out.into_inner()
    }

    #[test]
    fn parse_bind_forms() {
        assert!(matches!(parse_bind("b3"), Bind::Button(3)));
        assert!(matches!(parse_bind(" a1+ "), Bind::AxisPos(1)));
        assert!(matches!(parse_bind("a0-"), Bind::AxisNeg(0)));
        assert!(matches!(parse_bind(""), Bind::None));
        assert!(matches!(parse_bind("a2"), Bind::None));
        assert!(matches!(parse_bind("bx"), Bind::None));
    }

    #[test]
    fn buttons_fire_once_per_press() {
        let p = profile(false, &[("launch", "b0"), ("back", "a1-")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[false], &[0.0, 0.0], t);
        assert_eq!(run(&mut nav, &p, &[true], &[0.0, 0.0], t), [Action::Launch]);
        // Held: no repeat.
        assert!(run(&mut nav, &p, &[true], &[0.0, 0.0], t).is_empty());
        assert!(run(&mut nav, &p, &[false], &[0.0, 0.0], t).is_empty());
        assert_eq!(run(&mut nav, &p, &[true], &[0.0, 0.0], t), [Action::Launch]);
        // An axis bind past the deadzone is a press too.
        assert_eq!(run(&mut nav, &p, &[true], &[0.0, -0.9], t), [Action::Back]);
        assert!(run(&mut nav, &p, &[true], &[0.0, -0.3], t).is_empty());
    }

    #[test]
    fn prime_swallows_a_button_held_across_it() {
        let p = profile(false, &[("launch", "b0"), ("nav-right", "b1")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[true, true], &[], t);
        // Still held: neither the edge nor a fresh nav press.
        assert!(run(&mut nav, &p, &[true, true], &[], t).is_empty());
        assert!(run(&mut nav, &p, &[false, false], &[], t).is_empty());
        assert_eq!(run(&mut nav, &p, &[true, false], &[], t), [Action::Launch]);
    }

    #[test]
    fn held_direction_repeats_and_accelerates() {
        let p = profile(false, &[("nav-left", "b0"), ("nav-right", "b1")]);
        let mut nav = NavState::default();
        let t0 = Instant::now();
        nav.prime(&p, &[false, false], &[], t0);
        assert_eq!(
            run(&mut nav, &p, &[false, true], &[], t0),
            [Action::NavRight]
        );
        assert_eq!(nav.next_repeat_deadline(), Some(t0 + ms(300)));
        // Nothing before the first deadline.
        assert!(run(&mut nav, &p, &[false, true], &[], t0 + ms(299)).is_empty());
        let mut at = t0 + ms(300);
        let mut gaps = Vec::new();
        for _ in 0..12 {
            assert_eq!(
                run(&mut nav, &p, &[false, true], &[], at),
                [Action::NavRight]
            );
            let next = nav.next_repeat_deadline().unwrap();
            gaps.push((next - at).as_millis());
            at = next;
        }
        assert_eq!(&gaps[..3], &[274, 248, 222]);
        assert_eq!(*gaps.last().unwrap(), 80, "floor: {gaps:?}");
        // Release stops it; the other way starts over at the slow rate.
        assert!(run(&mut nav, &p, &[false, false], &[], at).is_empty());
        assert_eq!(nav.next_repeat_deadline(), None);
        assert_eq!(
            run(&mut nav, &p, &[true, false], &[], at),
            [Action::NavLeft]
        );
        assert_eq!(nav.next_repeat_deadline(), Some(at + ms(300)));
    }

    #[test]
    fn turntable_steps_by_travel_and_wraps() {
        let p = profile(true, &[("nav-left", "a0-"), ("nav-right", "a0+")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[], &[0.0], t);
        // 0.32 of travel is two 0.15 steps, with the rest carried.
        assert_eq!(
            run(&mut nav, &p, &[], &[0.32], t),
            [Action::NavRight, Action::NavRight]
        );
        assert_eq!(run(&mut nav, &p, &[], &[0.45], t), [Action::NavRight]);
        // Back the other way.
        assert_eq!(run(&mut nav, &p, &[], &[0.25], t), [Action::NavLeft]);
        // Crossing the wrap from +1 to -1 is a small forward move, not a spin.
        let mut nav = NavState::default();
        nav.prime(&p, &[], &[0.95], t);
        assert_eq!(run(&mut nav, &p, &[], &[-0.85], t), [Action::NavRight]);
        // Turntable motion never schedules a repeat.
        assert_eq!(nav.next_repeat_deadline(), None);
    }

    #[test]
    fn turntable_direction_follows_the_bound_sign() {
        let p = profile(true, &[("nav-left", "a0+"), ("nav-right", "a0-")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[], &[0.0], t);
        assert_eq!(run(&mut nav, &p, &[], &[0.16], t), [Action::NavLeft]);
    }

    #[test]
    fn capture_takes_the_first_new_press() {
        let mut acc = HashMap::new();
        assert_eq!(
            detect_capture(&[true, true], &[], &[true, false], &[], &mut acc).as_deref(),
            Some("b1")
        );
        // Held since before: not a capture.
        assert_eq!(detect_capture(&[true], &[], &[true], &[], &mut acc), None);
    }

    #[test]
    fn capture_commits_an_axis_after_enough_travel() {
        let mut acc = HashMap::new();
        assert_eq!(detect_capture(&[], &[0.3], &[], &[0.0], &mut acc), None);
        assert_eq!(
            detect_capture(&[], &[0.6], &[], &[0.3], &mut acc).as_deref(),
            Some("a0+")
        );
        let mut acc = HashMap::new();
        // Wrapping from -0.9 to 0.9 is 0.2 of backward travel, not 1.8 forward.
        assert_eq!(detect_capture(&[], &[0.9], &[], &[-0.9], &mut acc), None);
        assert_eq!(
            detect_capture(&[], &[0.5], &[], &[0.9], &mut acc).as_deref(),
            Some("a0-")
        );
    }

    #[test]
    fn capture_listens_to_every_device_with_the_id() {
        let mut cap = Capture::default();
        let idle = [false, false];
        let pressed = [false, true];
        // First tick records the baseline.
        let devs = [
            (1, "pad", &idle[..], &[][..]),
            (2, "pad", &idle[..], &[][..]),
        ];
        assert_eq!(cap.step("pad", devs.into_iter()), None);
        // The second identical pad, or another id entirely.
        let devs = [
            (1, "pad", &idle[..], &[][..]),
            (2, "pad", &pressed[..], &[][..]),
            (3, "other", &pressed[..], &[][..]),
        ];
        assert_eq!(cap.step("pad", devs.into_iter()).as_deref(), Some("b1"));
        // A button held when the capture began isn't the answer.
        let mut cap = Capture::default();
        let devs = [(1, "pad", &pressed[..], &[][..])];
        assert_eq!(cap.step("pad", devs.into_iter()), None);
        assert_eq!(cap.step("pad", devs.into_iter()), None);
    }

    #[test]
    fn direction_held_across_a_prime_waits_for_release() {
        let p = profile(false, &[("nav-left", "b0"), ("nav-right", "b1")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[false, true], &[], t);
        // No step, and no autorepeat later either.
        assert!(run(&mut nav, &p, &[false, true], &[], t + ms(400)).is_empty());
        assert_eq!(nav.next_repeat_deadline(), None);
        assert!(run(&mut nav, &p, &[false, false], &[], t + ms(500)).is_empty());
        assert_eq!(
            run(&mut nav, &p, &[false, true], &[], t + ms(600)),
            [Action::NavRight]
        );
    }

    /// One tick of the input loop for a device after a resume.
    fn tick(
        nav: &mut NavState,
        p: &Profile,
        buttons: &[bool],
        axes: &[f64],
        reports: u64,
        now: Instant,
    ) -> Vec<Action> {
        if nav.settle(p, buttons, axes, reports, now) {
            run(nav, p, buttons, axes, now)
        } else {
            Vec::new()
        }
    }

    #[test]
    fn resume_primes_from_the_first_fresh_report() {
        let p = profile(false, &[("launch", "b0")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[false], &[], t);
        nav.resume(10, t);
        // Stale state: wait, and wake for the deadline.
        assert!(tick(&mut nav, &p, &[false], &[], 10, t).is_empty());
        assert_eq!(nav.next_repeat_deadline(), Some(t + RESUME_WAIT));
        // The first report shows launch held (from in the game): a baseline.
        assert!(tick(&mut nav, &p, &[true], &[], 11, t + ms(1)).is_empty());
        assert!(tick(&mut nav, &p, &[true], &[], 12, t + ms(2)).is_empty());
        assert!(tick(&mut nav, &p, &[false], &[], 13, t + ms(3)).is_empty());
        assert_eq!(
            tick(&mut nav, &p, &[true], &[], 14, t + ms(4)),
            [Action::Launch]
        );
    }

    #[test]
    fn resume_without_a_report_trusts_the_old_state() {
        let p = profile(true, &[("launch", "b0"), ("nav-left", "a0-")]);
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[false], &[0.0], t);
        nav.resume(5, t);
        assert!(tick(&mut nav, &p, &[false], &[0.0], 5, t + ms(199)).is_empty());
        // The wait runs out: translate runs on the standing state.
        assert!(tick(&mut nav, &p, &[false], &[0.0], 5, t + RESUME_WAIT).is_empty());
        assert_eq!(nav.next_repeat_deadline(), None);
        // The next report is a real press, so it counts; the turntable moved
        // during the game, which isn't nav.
        assert_eq!(
            tick(&mut nav, &p, &[true], &[0.8], 6, t + ms(300)),
            [Action::Launch]
        );
        assert_eq!(
            tick(&mut nav, &p, &[true], &[0.97], 7, t + ms(301)),
            [Action::NavRight]
        );
    }

    #[test]
    fn up_down_repeat_on_their_own() {
        let p = profile(
            true,
            &[
                ("nav-left", "a0-"),
                ("nav-right", "a0+"),
                ("nav-up", "b0"),
                ("nav-down", "b1"),
            ],
        );
        assert!(p.origin().vertical);
        assert_eq!(p.origin().pad.as_deref(), Some("pad"));
        let mut nav = NavState::default();
        let t = Instant::now();
        nav.prime(&p, &[false, false], &[0.0], t);
        // Down held while the turntable spins: both come through.
        assert_eq!(
            run(&mut nav, &p, &[false, true], &[0.16], t),
            [Action::NavRight, Action::NavDown]
        );
        assert_eq!(nav.next_repeat_deadline(), Some(t + ms(300)));
        assert_eq!(
            run(&mut nav, &p, &[false, true], &[0.16], t + ms(300)),
            [Action::NavDown]
        );
        assert_eq!(
            run(&mut nav, &p, &[true, false], &[0.16], t + ms(301)),
            [Action::NavUp]
        );
        // Only one of the pair bound: not a vertical source.
        assert!(!profile(false, &[("nav-up", "b0")]).origin().vertical);
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }
}
