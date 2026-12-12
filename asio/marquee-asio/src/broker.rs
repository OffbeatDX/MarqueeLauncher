//! Hardware ownership lives outside the game. Control RPC is deliberately separate
//! from audio: each hardware callback requests and waits for its game buffer.
//! The bounded handoff preserves ASIO callback completion semantics without an
//! extra period of buffering. Disconnect cancels the wait before hardware stop.
#![allow(non_upper_case_globals)]
use crate::{
    abi::*,
    asio_out::DownstreamDriver,
    logging::{Level, Logger},
};
use core::ffi::c_void;
use serde::{Deserialize, Serialize};
use std::{
    cell::UnsafeCell,
    fs::File,
    io::{Read, Write},
    os::windows::{io::FromRawHandle, process::CommandExt},
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex, MutexGuard,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::*,
    Storage::FileSystem::*,
    System::{Memory::*, Pipes::*, Threading::*},
};

const VERSION: u32 = 3;
const CALLBACK_TIMEOUT: Duration = Duration::from_millis(100);
const MAX_FRAMES: usize = 4096;
const SLOTS: usize = 16;
const FREE: u32 = 0;
const WRITING: u32 = 1;
const READY: u32 = 2;
const FILLING: u32 = 3;
const DONE: u32 = 4;
const READING: u32 = 5;
const HIDDEN: u32 = 0x08000000;
const EVT_RESET: u32 = 1;
const EVT_RESYNC: u32 = 2;
const EVT_LATENCY: u32 = 4;
const EVT_RATE: u32 = 8;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Request {
    pub op: String,
    pub rate: f64,
    pub frames: i32,
    pub name: String,
}
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Reply {
    pub code: i32,
    pub rate: f64,
    pub values: [i32; 4],
    pub error: String,
}
fn send<T: Serialize>(f: &mut File, v: &T) -> Result<(), String> {
    let bytes = serde_json::to_vec(v).map_err(err)?;
    if bytes.len() > 65536 {
        return Err("oversized audio control message".into());
    }
    f.write_all(&(bytes.len() as u32).to_le_bytes())
        .map_err(err)?;
    f.write_all(&bytes).map_err(err)
}
fn receive<T: serde::de::DeserializeOwned>(f: &mut File) -> Result<T, String> {
    let mut size = [0; 4];
    f.read_exact(&mut size).map_err(err)?;
    let n = u32::from_le_bytes(size) as usize;
    if n > 65536 {
        return Err("oversized audio control message".into());
    }
    let mut bytes = vec![0; n];
    f.read_exact(&mut bytes).map_err(err)?;
    serde_json::from_slice(&bytes).map_err(err)
}
fn valid_session_name(name: &str) -> bool {
    name.starts_with("MarqueeAudio-")
        && name.len() <= 128
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn expected_client_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("MarqueeAudio-")?;
    let (pid_str, _) = rest.split_once('-')?;
    pid_str.parse::<u32>().ok().filter(|&p| p != 0)
}
fn unique_name() -> String {
    let mut guid = windows_sys::core::GUID {
        data1: 0,
        data2: 0,
        data3: 0,
        data4: [0; 8],
    };
    // SAFETY: `guid` is a local out-parameter that outlives the call.
    unsafe {
        windows_sys::Win32::System::Com::CoCreateGuid(&mut guid);
    }
    format!(
        "MarqueeAudio-{}-{:08x}-{:04x}-{:04x}-{:016x}",
        std::process::id(),
        guid.data1,
        guid.data2,
        guid.data3,
        u64::from_le_bytes(guid.data4)
    )
}

#[repr(C)]
struct Payload {
    sequence: u64,
    position: u64,
    timestamp: u64,
    index: i32,
    samples: [[i32; MAX_FRAMES]; 2],
}
#[repr(C)]
struct Slot {
    state: AtomicU32,
    sequence: AtomicU64,
    payload: UnsafeCell<Payload>,
}
#[repr(C)]
struct Block {
    version: AtomicU32,
    frames: AtomicU32,
    running: AtomicU32,
    misses: AtomicU32,
    max_callback_us: AtomicU32,
    callback_budget_us: AtomicU32,
    over_budget: AtomicU32,
    events: AtomicU32,
    pending_rate_bits: AtomicU64,
    sample_rate_bits: AtomicU64,
    slots: [Slot; SLOTS],
}
fn next_request(block: &Block) -> Option<&Slot> {
    for _ in 0..(SLOTS * 2) {
        let slot = block
            .slots
            .iter()
            .filter(|s| s.state.load(Ordering::Acquire) == READY)
            .min_by_key(|s| s.sequence.load(Ordering::Relaxed))?;
        if slot
            .state
            .compare_exchange(READY, FILLING, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            return Some(slot);
        }
    }
    None
}

struct Mapping {
    handle: HANDLE,
    event: HANDLE,
    completed: HANDLE,
    block: *mut Block,
}
// SAFETY: the handles are kernel objects usable from any thread. The block is
// shared through atomics, and each payload is accessed only by whichever side
// the slot's state machine currently gives it to (see request_audio and the
// client's stream thread), so sharing a Mapping is sound.
unsafe impl Send for Mapping {}
// SAFETY: as for Send.
unsafe impl Sync for Mapping {}
impl Mapping {
    fn open(name: &str, create: bool, frames: u32) -> Result<Arc<Self>, String> {
        if !valid_session_name(name) {
            return Err("invalid audio session name".into());
        }
        // SAFETY: the name buffers are live for their calls, and each handle is
        // checked before use and closed on every early return (by hand before
        // the Arc exists, by Drop after). The view is exactly size_of::<Block>()
        // (MapViewOfFile fails if the section is smaller), page-aligned, and
        // zero-filled at creation, which is a valid Block (atomics and ints).
        unsafe {
            let map_name = wide(&format!("Local\\{name}"));
            let handle = if create {
                let h = CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    std::ptr::null(),
                    PAGE_READWRITE,
                    0,
                    std::mem::size_of::<Block>() as u32,
                    map_name.as_ptr(),
                );
                let err = GetLastError();
                if h.is_null() {
                    return Err(format!("audio mapping: {err}"));
                }
                if err == ERROR_ALREADY_EXISTS {
                    CloseHandle(h);
                    return Err("audio mapping already exists".into());
                }
                h
            } else {
                let h = OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, map_name.as_ptr());
                if h.is_null() {
                    return Err(format!("audio mapping: {}", GetLastError()));
                }
                h
            };
            let view = MapViewOfFile(
                handle,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                std::mem::size_of::<Block>(),
            );
            if view.Value.is_null() {
                CloseHandle(handle);
                return Err("map audio buffers".into());
            }
            let event_name = wide(&format!("Local\\{name}-event"));
            let event = if create {
                CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr())
            } else {
                OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZE, 0, event_name.as_ptr())
            };
            if event.is_null() {
                UnmapViewOfFile(view);
                CloseHandle(handle);
                return Err("open audio event".into());
            }
            let completed_name = wide(&format!("Local\\{name}-completed"));
            let completed = if create {
                CreateEventW(std::ptr::null(), 0, 0, completed_name.as_ptr())
            } else {
                OpenEventW(EVENT_MODIFY_STATE | SYNCHRONIZE, 0, completed_name.as_ptr())
            };
            if completed.is_null() {
                CloseHandle(event);
                UnmapViewOfFile(view);
                CloseHandle(handle);
                return Err("open audio completion event".into());
            }
            let m = Arc::new(Self {
                handle,
                event,
                completed,
                block: view.Value.cast(),
            });
            if create {
                // A newly created pagefile mapping is zero-filled, including all atomics.
                (*m.block).frames.store(frames, Ordering::Relaxed);
                (*m.block).version.store(VERSION, Ordering::Release);
            } else if (*m.block).version.load(Ordering::Acquire) != VERSION
                || (*m.block).frames.load(Ordering::Relaxed) as usize > MAX_FRAMES
            {
                return Err("incompatible audio transport".into());
            }
            Ok(m)
        }
    }
    fn block(&self) -> &Block {
        // SAFETY: mapped for as long as `self` exists (unmapped only in Drop).
        unsafe { &*self.block }
    }
    fn cancel(&self) {
        self.block().running.store(0, Ordering::Release);
        // SAFETY: `completed` is an event handle owned by self until Drop.
        unsafe {
            SetEvent(self.completed);
        }
    }
    fn wake(&self) {
        // SAFETY: `event` is an event handle owned by self until Drop.
        unsafe {
            SetEvent(self.event);
        }
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: the view and handles were created in `open` and are released
        // only here; the last Arc is gone, so nothing references the block.
        unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.block.cast(),
            });
            CloseHandle(self.event);
            CloseHandle(self.completed);
            CloseHandle(self.handle);
        }
    }
}

#[repr(C)]
struct PositionVtbl([*const c_void; 24]);
// SAFETY: the vtable only stores immutable function pointers (and nulls).
unsafe impl Sync for PositionVtbl {}

static POSITION_VTBL: PositionVtbl = {
    let mut table = [std::ptr::null(); 24];
    table[17] = position_call as *const c_void;
    PositionVtbl(table)
};

// A stable, lock-free IASIO getSamplePosition target, used by driver.rs's RT path.
#[repr(C)]
struct Position {
    vtable: *const *const c_void,
    position: AtomicU64,
    timestamp: AtomicU64,
}
// SAFETY: `vtable` points to the immutable static `POSITION_VTBL`, and the
// remaining fields are atomics.
unsafe impl Send for Position {}
// SAFETY: as for Send; nothing is mutated except through the atomics.
unsafe impl Sync for Position {}
impl Position {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            vtable: POSITION_VTBL.0.as_ptr(),
            position: AtomicU64::new(0),
            timestamp: AtomicU64::new(0),
        })
    }
}
macro_rules! position_fn { ($abi:literal) => {
    unsafe extern $abi fn position_call(p:*mut c_void,s:*mut AsioSamples,t:*mut AsioTimeStamp)->AsioError {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if p.is_null() || s.is_null() || t.is_null() {
                return ASE_InvalidParameter;
            }
            let p=&*p.cast::<Position>();
            *s=AsioSamples::from_u64(p.position.load(Ordering::Acquire));
            *t=AsioSamples::from_u64(p.timestamp.load(Ordering::Acquire));
            ASE_OK
        })).unwrap_or(ASE_HWMalfunction)
    }
}; }
#[cfg(target_arch = "x86")]
position_fn!("thiscall");
#[cfg(not(target_arch = "x86"))]
position_fn!("system");

struct ClientStream {
    mapping: Arc<Mapping>,
    buffers: Vec<(i32, Box<[i32]>)>,
    active: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    callbacks: AsioCallbacks,
}
pub(crate) struct Client {
    pipe: Mutex<File>,
    stream: Mutex<Option<ClientStream>>,
    position: Arc<Position>,
    starting: AtomicBool,
}
struct ClearFlag<'a>(&'a AtomicBool);
impl Drop for ClearFlag<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
// The driver shares a Client with the stream thread. That holds without an
// `unsafe impl`: the raw handles are vouched for once, on `Mapping`/`Position`.
const _: fn() = || {
    fn shareable<T: Send + Sync>() {}
    shareable::<Client>();
};
impl Client {
    pub fn connect(driver: &str) -> Result<Self, String> {
        let name = unique_name();
        let helper = if cfg!(target_arch = "x86") {
            marquee_asio_shared::host_path_x86()
        } else {
            marquee_asio_shared::host_path_x64()
        };
        // The short-lived bootstrap exits before we initialize audio. The hardware
        // owner is consequently outside the live game tree targeted by taskkill /T.
        let status = Command::new(&helper)
            .args(["--bootstrap", &name])
            .creation_flags(HIDDEN)
            .status()
            .map_err(|e| format!("start {}: {e}; re-register this build", helper.display()))?;
        if !status.success() {
            return Err("audio host bootstrap failed".into());
        }
        let path = format!("\\\\.\\pipe\\{name}");
        let until = Instant::now() + Duration::from_secs(10);
        let mut file = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
            {
                Ok(f) => break f,
                Err(e) if Instant::now() >= until => {
                    return Err(format!("connect audio host: {e}"))
                }
                Err(_) => std::thread::sleep(Duration::from_millis(10)),
            }
        };
        send(
            &mut file,
            &Request {
                op: "init".into(),
                name: driver.into(),
                frames: VERSION as i32,
                ..Default::default()
            },
        )?;
        let reply: Reply = receive(&mut file)?;
        if reply.code != ASE_OK {
            return Err(reply.error);
        }
        Ok(Self {
            pipe: Mutex::new(file),
            stream: Mutex::new(None),
            position: Position::new(),
            starting: AtomicBool::new(false),
        })
    }
    pub fn call(&self, op: &str, rate: f64) -> Reply {
        self.request(Request {
            op: op.into(),
            rate,
            ..Default::default()
        })
    }
    fn request(&self, r: Request) -> Reply {
        let mut p = self.pipe.lock().unwrap_or_else(|e| e.into_inner());
        let result = send(&mut p, &r).and_then(|_| receive(&mut p));
        result.unwrap_or_else(|e| Reply {
            code: ASE_HWMalfunction,
            error: e,
            ..Default::default()
        })
    }
    /// Lock the stream, recovering it if a panic poisoned the mutex. The FFI
    /// guard turns a panic into an error code, so a poisoned lock must not
    /// make every later `stop`/`dispose` (and `Drop`) panic in turn.
    fn stream(&self) -> MutexGuard<'_, Option<ClientStream>> {
        self.stream.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn obj_ptr(&self) -> *mut c_void {
        Arc::as_ptr(&self.position) as *mut c_void
    }
    pub unsafe fn create_buffers(
        &self,
        infos: *mut AsioBufferInfo,
        n: i32,
        frames: i32,
        cbs: *mut AsioCallbacks,
    ) -> i32 {
        if infos.is_null()
            || cbs.is_null()
            || !(1..=2).contains(&n)
            || frames <= 0
            || frames as usize > MAX_FRAMES
        {
            return ASE_InvalidParameter;
        }
        let mut slot = self.stream();
        if slot.is_some() {
            return ASE_InvalidMode;
        }
        // SAFETY: non-null and `n` is 1..=2, checked above; the caller passes
        // the game's `createBuffers` array, valid for this call.
        let infos = std::slice::from_raw_parts_mut(infos, n as usize);
        let mut used = 0;
        for i in infos.iter() {
            if i.isInput != 0 || !(0..2).contains(&i.channelNum) || used & (1 << i.channelNum) != 0
            {
                return ASE_InvalidParameter;
            }
            used |= 1 << i.channelNum;
        }
        let name = unique_name();
        let mapping = match Mapping::open(&name, true, frames as u32) {
            Ok(m) => m,
            Err(_) => return ASE_NoMemory,
        };
        let r = self.request(Request {
            op: "prepare".into(),
            frames,
            name,
            ..Default::default()
        });
        if r.code != ASE_OK {
            return r.code;
        }
        let mut buffers = Vec::new();
        for i in infos {
            let mut b = vec![0i32; frames as usize * 2].into_boxed_slice();
            // SAFETY: `frames` is in bounds of a `2 * frames` slice. The game
            // keeps these pointers until disposeBuffers; the boxes live in the
            // ClientStream, and moving a Box doesn't move its heap data, so
            // they stay valid until `dispose` takes the stream.
            i.buffers = [
                b.as_mut_ptr().cast(),
                b.as_mut_ptr().add(frames as usize).cast(),
            ];
            buffers.push((i.channelNum, b));
        }
        *slot = Some(ClientStream {
            mapping,
            buffers,
            active: Arc::new(AtomicBool::new(false)),
            thread: None,
            // Copied, not retained: the stream thread calls the game's
            // callbacks through this copy, never through the game's pointer.
            callbacks: *cbs,
        });
        ASE_OK
    }
    pub fn start(&self) -> i32 {
        if self
            .starting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return ASE_InvalidMode;
        }
        let _starting = ClearFlag(&self.starting);
        {
            let mut lock = self.stream();
            let Some(s) = lock.as_mut() else {
                return ASE_InvalidMode;
            };
            if s.thread.is_some() {
                return ASE_InvalidMode;
            }
            let m = s.mapping.clone();
            let active = s.active.clone();
            let position = self.position.clone();
            let cbs = s.callbacks;
            // Our own allocation's size, not the shared block's copy, which the
            // host process can write: the copy below must stay inside `buffers`.
            let frames = s.buffers.first().map_or(0, |(_, b)| b.len() / 2);
            let ptrs: Vec<(usize, usize)> = s
                .buffers
                .iter_mut()
                .map(|(ch, b)| (*ch as usize, b.as_mut_ptr() as usize))
                .collect();
            // No callback is alive after a successful stop. Retire old queued work
            // before starting the next consumer, so restart cannot race a slot reset.
            for slot in &m.block().slots {
                slot.state.store(FREE, Ordering::Release);
            }
            m.block().events.store(0, Ordering::Release);
            // SAFETY: both events are owned by the mapping, which `m` keeps alive.
            unsafe {
                ResetEvent(m.event);
                ResetEvent(m.completed);
            }
            position.position.store(0, Ordering::Release);
            position.timestamp.store(0, Ordering::Release);
            active.store(true, Ordering::Release);
            s.thread = match std::thread::Builder::new()
                .name("marquee-client-audio".into())
                .spawn(move || {
                    let _priority = RealtimePriority::new();
                    let mut last_sequence = None;
                    while active.load(Ordering::Acquire) {
                        // SAFETY: `m` keeps the mapping and its event alive.
                        unsafe {
                            WaitForSingleObject(m.event, 20);
                        }
                        if !active.load(Ordering::Acquire) {
                            break;
                        }
                        let ev = m.block().events.swap(0, Ordering::AcqRel);
                        if ev & EVT_RATE != 0 {
                            if let Some(cb) = cbs.sampleRateDidChange {
                                let rate = f64::from_bits(
                                    m.block().pending_rate_bits.load(Ordering::Acquire),
                                );
                                // SAFETY: the game's callback is valid until disposeBuffers.
                                unsafe { cb(rate) };
                            }
                        }
                        if let Some(msg) = cbs.asioMessage {
                            for (bit, selector) in [
                                (EVT_RESET, kAsioResetRequest),
                                (EVT_RESYNC, kAsioResyncRequest),
                                (EVT_LATENCY, kAsioLatenciesChanged),
                            ] {
                                if ev & bit != 0 {
                                    // SAFETY: the game's callback is valid until disposeBuffers;
                                    // these notification selectors take no pointer arguments.
                                    unsafe {
                                        msg(
                                            selector,
                                            0,
                                            std::ptr::null_mut(),
                                            std::ptr::null_mut(),
                                        );
                                    }
                                }
                            }
                        }
                        // Drain in hardware order before sleeping: USB drivers may deliver
                        // multiple callbacks in a burst and auto-reset events coalesce.
                        let mut drained = 0usize;
                        while active.load(Ordering::Acquire) && drained < SLOTS * 2 {
                            let Some(slot) = next_request(m.block()) else {
                                break;
                            };
                            drained += 1;
                            // SAFETY: next_request moved the slot READY -> FILLING,
                            // which makes this thread the payload's expected writer
                            // until it stores DONE/FREE. We copy header fields via
                            // volatile reads into locals before checking `half`, avoid
                            // holding any `&mut Payload` across `cb`, and copy `frames`
                            // inside our own allocated buffers.
                            unsafe {
                                let p = slot.payload.get();
                                let seq =
                                    std::ptr::read_volatile(std::ptr::addr_of!((*p).sequence));
                                let idx = std::ptr::read_volatile(std::ptr::addr_of!((*p).index));
                                let pos =
                                    std::ptr::read_volatile(std::ptr::addr_of!((*p).position));
                                let ts =
                                    std::ptr::read_volatile(std::ptr::addr_of!((*p).timestamp));
                                let half = idx as usize;
                                if half > 1 || last_sequence.is_some_and(|last| seq <= last) {
                                    slot.state.store(FREE, Ordering::Release);
                                    continue;
                                }
                                last_sequence = Some(seq);
                                position.position.store(pos, Ordering::Release);
                                position.timestamp.store(ts, Ordering::Release);
                                if let Some(cb) = cbs.bufferSwitchTimeInfo {
                                    let rate = f64::from_bits(
                                        m.block().sample_rate_bits.load(Ordering::Acquire),
                                    );
                                    let mut t = AsioTime::default();
                                    t.timeInfo.samplePosition = AsioSamples::from_u64(pos);
                                    t.timeInfo.systemTime = AsioSamples::from_u64(ts);
                                    if rate.is_finite() && rate > 0.0 {
                                        t.timeInfo.sampleRate = rate;
                                        t.timeInfo.speed = 1.0;
                                        t.timeInfo.flags = 15;
                                    } else {
                                        t.timeInfo.flags = 3;
                                    }
                                    cb(&mut t, half as i32, ASIO_TRUE);
                                } else if let Some(cb) = cbs.bufferSwitch {
                                    cb(half as i32, ASIO_TRUE);
                                }
                                for ch in 0..2 {
                                    if !ptrs.iter().any(|&(c, _)| c == ch) {
                                        let dst = std::ptr::addr_of_mut!((*p).samples[ch][0]);
                                        std::ptr::write_bytes(dst, 0, frames);
                                    }
                                }
                                for &(ch, base) in &ptrs {
                                    if ch < 2 {
                                        let dst = std::ptr::addr_of_mut!((*p).samples[ch][0]);
                                        std::ptr::copy_nonoverlapping(
                                            (base as *const i32).add(half * frames),
                                            dst,
                                            frames,
                                        );
                                    }
                                }
                            }
                            slot.state.store(DONE, Ordering::Release);
                            // SAFETY: `m` keeps the mapping and its event alive.
                            unsafe {
                                SetEvent(m.completed);
                            }
                        }
                    }
                }) {
                Ok(t) => Some(t),
                Err(_) => {
                    s.active.store(false, Ordering::Release);
                    return ASE_NoMemory;
                }
            };
        }
        // Release `self.stream()` before blocking on the IPC "start" call so a
        // callback fired synchronously during `ds.start()` can never deadlock on it.
        let r = self.call("start", 0.0).code;
        if r != ASE_OK {
            self.stop_thread();
        }
        r
    }
    fn stop_thread(&self) {
        let thread = {
            let mut stream = self.stream();
            stream.as_mut().and_then(|s| {
                s.active.store(false, Ordering::Release);
                s.mapping.wake();
                s.thread.take()
            })
        };
        // A host callback may re-enter a control method. Never join it under
        // the stream mutex it would need to acquire.
        if let Some(t) = thread {
            let _ = t.join();
        }
    }
    pub fn stop(&self) -> i32 {
        if self
            .stream()
            .as_ref()
            .and_then(|s| s.thread.as_ref())
            .is_some_and(|t| t.thread().id() == std::thread::current().id())
        {
            return ASE_InvalidMode;
        }
        let r = self.call("stop", 0.0).code;
        self.stop_thread();
        r
    }
    pub fn dispose(&self) -> i32 {
        let r = self.stop();
        if r != ASE_OK {
            return r;
        }
        let r = self.call("dispose", 0.0).code;
        if r == ASE_OK {
            self.stream().take();
        }
        r
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.stop();
        let _ = self.call("dispose", 0.0);
    }
}

struct RealtimePriority(HANDLE);
impl RealtimePriority {
    fn new() -> Self {
        // SAFETY: the task name and `index` are locals that outlive the call;
        // a null result (no MMCSS) is handled by Drop.
        unsafe {
            let mut index = 0;
            Self(AvSetMmThreadCharacteristicsW(
                wide("Pro Audio").as_ptr(),
                &mut index,
            ))
        }
    }
}
impl Drop for RealtimePriority {
    fn drop(&mut self) {
        // SAFETY: reverts the handle `new` got, on the same thread (the guard
        // is a local of the thread that created it), and only if it is non-null.
        unsafe {
            if !self.0.is_null() {
                AvRevertMmThreadCharacteristics(self.0);
            }
        }
    }
}

struct HardwareStream {
    // Points to `serve()`'s boxed `DownstreamDriver`, which stays at a stable
    // heap address and is dropped *before* any `HardwareStream` (releasing the
    // vendor COM object while every callback-reachable box and buffer is live).
    driver: *const DownstreamDriver,
    map: Arc<Mapping>,
    frames: usize,
    infos: Vec<AsioBufferInfo>,
    formats: [i32; 2],
    callbacks: Box<AsioCallbacks>,
    sequence: AtomicU64,
}
static HARDWARE: AtomicPtr<HardwareStream> = AtomicPtr::new(std::ptr::null_mut());
struct ClearHardware;
impl Drop for ClearHardware {
    fn drop(&mut self) {
        HARDWARE.store(std::ptr::null_mut(), Ordering::Release);
    }
}
// Returns exclusive ownership of this request's completed payload. A late writer
// retains its slot on timeout; neither cancellation nor the next callback can
// reclaim FILLING storage while the game is modifying it.
unsafe fn request_audio(
    map: &Mapping,
    seq: u64,
    index: i32,
    position: u64,
    timestamp: u64,
    timeout: Duration,
) -> Option<&Slot> {
    let b = map.block();
    if b.running.load(Ordering::Acquire) == 0 {
        return None;
    }
    let slot = &b.slots[seq as usize % SLOTS];
    let state = slot.state.load(Ordering::Acquire);
    if !matches!(state, FREE | DONE | READY)
        || slot
            .state
            .compare_exchange(state, WRITING, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
    {
        return None;
    }
    let p = slot.payload.get();
    std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).sequence), seq);
    std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).index), index);
    std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).position), position);
    std::ptr::write_volatile(std::ptr::addr_of_mut!((*p).timestamp), timestamp);
    slot.sequence.store(seq, Ordering::Relaxed);
    slot.state.store(READY, Ordering::Release);
    let started = Instant::now();
    map.wake();
    loop {
        if b.running.load(Ordering::Acquire) == 0 {
            break;
        }
        if slot
            .state
            .compare_exchange(DONE, READING, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
        {
            let elapsed_us = started.elapsed().as_micros().min(u32::MAX as u128) as u32;
            b.max_callback_us.fetch_max(elapsed_us, Ordering::Relaxed);
            let budget = b.callback_budget_us.load(Ordering::Relaxed);
            if budget != 0 && elapsed_us > budget {
                b.over_budget.fetch_add(1, Ordering::Relaxed);
            }
            return Some(slot);
        }
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        WaitForSingleObject(map.completed, remaining.as_millis().max(1) as u32);
    }
    // Cancel work that hasn't begun. FILLING remains owned by the game.
    let _ = slot
        .state
        .compare_exchange(READY, FREE, Ordering::AcqRel, Ordering::Relaxed);
    None
}
unsafe fn render(index: i32) {
    let ptr = HARDWARE.load(Ordering::Acquire);
    if ptr.is_null() || !(0..=1).contains(&index) {
        return;
    }
    let h = &*ptr;
    let driver = &*h.driver;
    let seq = h.sequence.fetch_add(1, Ordering::Relaxed);
    let mut pos = AsioSamples::default();
    let mut ts = AsioSamples::default();
    crate::asio_out::call_get_sample_position(driver.obj_ptr(), &mut pos, &mut ts);
    let completed = request_audio(
        &h.map,
        seq,
        index,
        pos.to_u64(),
        ts.to_u64(),
        CALLBACK_TIMEOUT,
    );
    for ch in 0..2 {
        let src = completed.map(|slot| std::ptr::addr_of!((*slot.payload.get()).samples[ch][0]));
        encode(
            src,
            h.infos[ch].buffers[index as usize],
            h.frames,
            h.formats[ch],
        );
    }
    if let Some(slot) = completed {
        slot.state.store(FREE, Ordering::Release);
    } else if h.map.block().running.load(Ordering::Acquire) != 0 {
        h.map.block().misses.fetch_add(1, Ordering::Relaxed);
    }
    let _ = driver.output_ready();
}
macro_rules! callbacks {($abi:literal)=>{
    unsafe extern $abi fn hw_switch(i:i32,_d:i32){
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(i)));
    }
    unsafe extern $abi fn hw_time(p:*mut AsioTime,i:i32,_d:i32)->*mut AsioTime{
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| render(i)));
        p
    }
    unsafe extern $abi fn hw_rate(r:f64){
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let h=HARDWARE.load(Ordering::Acquire);
            if !h.is_null(){
                if r.is_finite() && r > 0.0 {
                    (*h).map.block().pending_rate_bits.store(r.to_bits(), Ordering::Release);
                }
                (*h).map.block().events.fetch_or(EVT_RATE, Ordering::AcqRel);
                (*h).map.wake();
            }
        }));
    }
    unsafe extern $abi fn hw_message(s:i32,v:i32,_p:*mut c_void,_o:*mut f64)->i32 {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            match s {
                kAsioSelectorSupported=>matches!(v,kAsioEngineVersion|kAsioResetRequest|kAsioResyncRequest|kAsioLatenciesChanged|kAsioSupportsTimeInfo) as i32,
                kAsioEngineVersion=>2,
                kAsioSupportsTimeInfo=>1,
                kAsioResetRequest|kAsioResyncRequest|kAsioLatenciesChanged=>{
                    let bit = match s {
                        kAsioResyncRequest => EVT_RESYNC,
                        kAsioLatenciesChanged => EVT_LATENCY,
                        _ => EVT_RESET,
                    };
                    let h=HARDWARE.load(Ordering::Acquire);
                    if !h.is_null(){
                        (*h).map.block().events.fetch_or(bit, Ordering::AcqRel);
                        (*h).map.wake();
                    }
                    1
                }
                _=>0
            }
        })).unwrap_or(0)
    }
};}
#[cfg(target_arch = "x86")]
callbacks!("C");
#[cfg(not(target_arch = "x86"))]
callbacks!("system");

fn supported_format(t: i32) -> bool {
    matches!(t, 16 | 17 | 18 | 19 | 20 | 24 | 25 | 26 | 27)
}
unsafe fn encode(src: Option<*const i32>, dst: *mut c_void, n: usize, t: i32) {
    if dst.is_null() {
        return;
    }
    #[inline(always)]
    unsafe fn sample_at(src: Option<*const i32>, i: usize) -> i32 {
        src.map_or(0, |s| std::ptr::read_volatile(s.add(i)))
    }
    match t {
        16 => {
            let p = dst.cast::<i16>();
            for i in 0..n {
                *p.add(i) = (sample_at(src, i) >> 16) as i16;
            }
        }
        17 => {
            let p = dst.cast::<u8>();
            for i in 0..n {
                let bytes = (sample_at(src, i) >> 8).to_le_bytes();
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), p.add(i * 3), 3);
            }
        }
        18 => {
            let p = dst.cast::<i32>();
            for i in 0..n {
                *p.add(i) = sample_at(src, i);
            }
        }
        19 => {
            let p = dst.cast::<f32>();
            for i in 0..n {
                *p.add(i) = (sample_at(src, i) as f64 / 2147483648.0) as f32;
            }
        }
        20 => {
            let p = dst.cast::<f64>();
            for i in 0..n {
                *p.add(i) = sample_at(src, i) as f64 / 2147483648.0;
            }
        }
        24..=27 => {
            let bits = [16, 18, 20, 24][(t - 24) as usize];
            let shift = 32 - bits;
            let p = dst.cast::<i32>();
            for i in 0..n {
                *p.add(i) = sample_at(src, i) >> shift;
            }
        }
        _ => {}
    }
}

fn prepare(driver: &DownstreamDriver, r: &Request) -> Result<Box<HardwareStream>, String> {
    if r.frames <= 0 || r.frames as usize > MAX_FRAMES {
        return Err("buffer size outside transport limits".into());
    }
    let map = Mapping::open(&r.name, false, 0)?;
    if map.block().frames.load(Ordering::Relaxed) != r.frames as u32 {
        return Err("buffer size mismatch".into());
    }
    let mut h = Box::new(HardwareStream {
        map,
        driver: driver as *const DownstreamDriver,
        frames: r.frames as usize,
        infos: Vec::new(),
        formats: [0; 2],
        callbacks: Box::new(AsioCallbacks {
            bufferSwitch: Some(hw_switch),
            bufferSwitchTimeInfo: Some(hw_time),
            sampleRateDidChange: Some(hw_rate),
            asioMessage: Some(hw_message),
        }),
        sequence: AtomicU64::new(0),
    });
    let mut rate = 0.0;
    // SAFETY: live driver borrowed from `serve()`; the out-pointer is a local.
    if unsafe { driver.get_sample_rate(&mut rate) } != ASE_OK || !rate.is_finite() || rate <= 0.0 {
        return Err("hardware sample rate unavailable".into());
    }
    h.map
        .block()
        .sample_rate_bits
        .store(rate.to_bits(), Ordering::Release);
    h.map.block().callback_budget_us.store(
        (r.frames as f64 * 1_000_000.0 / rate) as u32,
        Ordering::Relaxed,
    );
    for ch in 0..2 {
        let mut ci = AsioChannelInfo {
            channel: ch,
            isInput: 0,
            isActive: 0,
            channelGroup: 0,
            sample_type: 0,
            name: [0; 32],
        };
        // SAFETY: live driver; `ci` is a local.
        let rc = unsafe { driver.get_channel_info(&mut ci) };
        if rc != ASE_OK || !supported_format(ci.sample_type) {
            return Err(format!(
                "unsupported hardware channel {ch} format {} ({rc})",
                ci.sample_type
            ));
        }
        h.formats[ch as usize] = ci.sample_type;
        h.infos.push(AsioBufferInfo {
            isInput: 0,
            channelNum: ch,
            buffers: [std::ptr::null_mut(); 2],
        });
    }
    // SAFETY: `infos` holds exactly the 2 entries passed and is only read back
    // after the call. The callbacks are boxed in `h`, which serve keeps (in
    // `stream`, then `retired`) until after the vendor driver is released,
    // because the driver retains that pointer and calls through it.
    let rc = unsafe { driver.create_buffers(h.infos.as_mut_ptr(), 2, r.frames, &mut *h.callbacks) };
    if rc != ASE_OK {
        return Err(format!("hardware createBuffers: {rc}"));
    }
    for ch in 0..2 {
        for half in 0..2 {
            // SAFETY: createBuffers succeeded, so each half is a driver buffer
            // of `h.frames` samples in the channel's (supported) format.
            unsafe {
                encode(None, h.infos[ch].buffers[half], h.frames, h.formats[ch]);
            }
        }
    }
    Ok(h)
}

pub fn host_main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 3 {
        return 2;
    }
    if args[1] == "--bootstrap" {
        return match std::env::current_exe().ok().and_then(|exe| {
            Command::new(exe)
                .args(["--serve", &args[2]])
                .creation_flags(HIDDEN)
                .spawn()
                .ok()
        }) {
            Some(_) => 0,
            None => 2,
        };
    }
    if args[1] != "--serve" || !args[2].starts_with("MarqueeAudio-") {
        return 2;
    }
    let dir = marquee_asio_shared::asio_data_dir();
    prune_host_logs(&dir, KEEP_HOST_LOGS);
    let level = Level::parse(&crate::driver::load_config().log_level);
    let log = Logger::open(
        dir.join(format!("asio-host-{}.log", std::process::id())),
        level,
    );
    match serve(&args[2], &log) {
        Ok(()) => 0,
        Err(e) => {
            log.error(&e);
            1
        }
    }
}
/// One log per host process (hosts can briefly overlap while an old one cleans
/// up), so without pruning they accumulate one per game session.
const KEEP_HOST_LOGS: usize = 8;

/// Delete all but the newest `keep` host logs. A log still open by a live host
/// fails to delete and is simply kept.
fn prune_host_logs(dir: &std::path::Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut logs: Vec<(std::time::SystemTime, std::path::PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| {
            let n = e.file_name();
            let n = n.to_string_lossy();
            n.starts_with("asio-host-") && n.ends_with(".log")
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    // `keep - 1`: this process is about to add one.
    let keep = keep.saturating_sub(1);
    if logs.len() <= keep {
        return;
    }
    logs.sort_by_key(|l| std::cmp::Reverse(l.0));
    for (_, path) in logs.drain(keep..) {
        let _ = std::fs::remove_file(path);
    }
}

fn serve(name: &str, log: &Logger) -> Result<(), String> {
    if !valid_session_name(name) {
        return Err("invalid audio session name".into());
    }
    let expected_pid = expected_client_pid(name);
    let path = wide(&format!("\\\\.\\pipe\\{name}"));
    // SAFETY: `path` is a NUL-terminated local; null security attributes are
    // allowed. The result is checked just below.
    let raw = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            65536,
            65536,
            0,
            std::ptr::null(),
        )
    };
    if raw == INVALID_HANDLE_VALUE {
        return Err("create audio control pipe".into());
    }
    // SAFETY: `raw` is a valid pipe handle nothing else owns; `pipe` closes it.
    let mut pipe = unsafe { File::from_raw_handle(raw.cast()) };
    // A bootstrap whose caller disappears must not leave a listening helper forever.
    // SAFETY: `raw` is live (owned by `pipe`); `mode` is a local, and the two
    // optional collection parameters may be null.
    unsafe {
        let mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
        SetNamedPipeHandleState(raw, &mode, std::ptr::null(), std::ptr::null());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        // SAFETY: `raw` is live; a null OVERLAPPED is valid for a handle not
        // opened for overlapped I/O, and `pid` is a local.
        let (connected, pid) = unsafe {
            ConnectNamedPipe(raw, std::ptr::null_mut());
            let mut pid = 0u32;
            (GetNamedPipeClientProcessId(raw, &mut pid) != 0, pid)
        };
        if connected {
            if expected_pid.is_some_and(|exp| pid != exp) {
                return Err("unexpected audio client process".into());
            }
            break;
        }
        if Instant::now() > deadline {
            return Err("audio client never connected".into());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: as above.
    unsafe {
        let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
        SetNamedPipeHandleState(raw, &mode, std::ptr::null(), std::ptr::null());
    }
    let init: Request = receive(&mut pipe)?;
    if init.op != "init" || init.frames != VERSION as i32 {
        let msg = "audio protocol mismatch".to_string();
        let _ = send(
            &mut pipe,
            &Reply {
                code: ASE_HWMalfunction,
                error: msg.clone(),
                ..Default::default()
            },
        );
        return Err(msg);
    }
    // Serializes old-owner cleanup with a new game opening the same hardware.
    let device_lock = match DeviceLock::acquire(&init.name) {
        Ok(lock) => lock,
        Err(e) => {
            let _ = send(
                &mut pipe,
                &Reply {
                    code: ASE_HWMalfunction,
                    error: e.clone(),
                    ..Default::default()
                },
            );
            return Err(e);
        }
    };
    // Declare stream storage *before* `ds` so even on panic unwind the vendor
    // COM object is released before any `Box<HardwareStream>`, callback table,
    // or buffer it could still touch is freed.
    let mut stream: Option<Box<HardwareStream>> = None;
    let mut retired: Vec<Box<HardwareStream>> = Vec::new();
    let ds = match crate::asio_out::load_local(&init.name, log) {
        Ok(d) => Box::new(d),
        Err(e) => {
            send(
                &mut pipe,
                &Reply {
                    code: ASE_HWMalfunction,
                    error: e.clone(),
                    ..Default::default()
                },
            )?;
            return Err(e);
        }
    };
    let _clear_hardware = ClearHardware;
    send(&mut pipe, &Reply::default())?;
    let result = (|| -> Result<(), String> {
        while let Ok(r) = receive::<Request>(&mut pipe) {
            let mut a = Reply::default();
            // SAFETY: `ds` is live (this function holds it). Out-pointers are
            // fields of the local `a`. "start" publishes a pointer to the boxed
            // stream; that box moves only into `retired` and is freed after the
            // vendor driver is released, so the callbacks never see it dangle.
            unsafe {
                match r.op.as_str() {
                    "rate" => a.code = ds.get_sample_rate(&mut a.rate),
                    "can_rate" => a.code = ds.can_sample_rate(r.rate),
                    "set_rate" => {
                        a.code = ds.set_sample_rate(r.rate);
                        if a.code == ASE_OK && r.rate.is_finite() && r.rate > 0.0 {
                            if let Some(h) = &stream {
                                h.map
                                    .block()
                                    .sample_rate_bits
                                    .store(r.rate.to_bits(), Ordering::Release);
                            }
                        }
                    }
                    "size" => {
                        let [mn, mx, pf, gr] = &mut a.values;
                        a.code = ds.get_buffer_size(mn, mx, pf, gr);
                        *mx = (*mx).min(MAX_FRAMES as i32);
                        // Auto follows the hardware control panel. Only the
                        // game-facing layer applies an explicit user override.
                        *pf = crate::driver::align_buffer_size(*pf, *mn, *mx, *gr);
                    }
                    "latency" => {
                        let mut i = 0;
                        let mut o = 0;
                        a.code = ds.get_latencies(&mut i, &mut o);
                        a.values = [0, o, 0, 0];
                    }
                    "prepare" => {
                        if stream.is_some() {
                            a.code = ASE_InvalidMode;
                        } else if retired.len() >= 16 {
                            a.code = ASE_NoMemory;
                            a.error = "too many prepared streams in session".into();
                        } else {
                            match prepare(&ds, &r) {
                                Ok(s) => stream = Some(s),
                                Err(e) => {
                                    a.code = ASE_HWMalfunction;
                                    a.error = e;
                                }
                            }
                        }
                    }
                    "start" => {
                        if let Some(h) = stream.as_ref() {
                            let mut rate = 0.0;
                            if ds.get_sample_rate(&mut rate) == ASE_OK
                                && rate.is_finite()
                                && rate > 0.0
                            {
                                h.map
                                    .block()
                                    .sample_rate_bits
                                    .store(rate.to_bits(), Ordering::Release);
                            }
                            h.sequence.store(0, Ordering::Relaxed);
                            h.map.block().events.store(0, Ordering::Release);
                            for slot in &h.map.block().slots {
                                slot.state.store(FREE, Ordering::Release);
                            }
                            h.map.block().running.store(1, Ordering::Release);
                            HARDWARE.store(
                                (&**h as *const HardwareStream).cast_mut(),
                                Ordering::Release,
                            );
                            a.code = ds.start();
                            if a.code != ASE_OK {
                                h.map.block().running.store(0, Ordering::Release);
                                HARDWARE.store(std::ptr::null_mut(), Ordering::Release);
                            }
                        } else {
                            a.code = ASE_InvalidMode;
                        }
                    }
                    "stop" => {
                        if let Some(h) = &stream {
                            h.map.cancel();
                        }
                        a.code = ds.stop();
                        log.info(&format!("stop: {}", a.code));
                    }
                    "dispose" => {
                        if let Some(h) = &stream {
                            h.map.cancel();
                        }
                        a.code = ds.stop();
                        if a.code == ASE_OK {
                            a.code = ds.dispose_buffers();
                        }
                        if a.code == ASE_OK {
                            HARDWARE.store(std::ptr::null_mut(), Ordering::Release);
                            if let Some(h) = stream.take() {
                                log.info(&format!(
                                    "dispose: callback timeouts={}, max handoff={} us, over-budget callbacks={}",
                                    h.map.block().misses.load(Ordering::Relaxed),
                                    h.map.block().max_callback_us.load(Ordering::Relaxed),
                                    h.map.block().over_budget.load(Ordering::Relaxed)
                                ));
                                retired.push(h);
                            }
                        }
                    }
                    "panel" => a.code = ds.control_panel(),
                    _ => a.code = ASE_InvalidParameter,
                }
            }
            send(&mut pipe, &a)?;
        }
        Ok(())
    })();
    log.info("client disconnected; stopping hardware");
    if let Some(h) = &stream {
        h.map.cancel();
        log.info(&format!(
            "disconnect: callback timeouts={}, max handoff={} us, over-budget callbacks={}",
            h.map.block().misses.load(Ordering::Relaxed),
            h.map.block().max_callback_us.load(Ordering::Relaxed),
            h.map.block().over_budget.load(Ordering::Relaxed)
        ));
    }
    // Stop new callbacks from loading `HARDWARE` before stopping/disposing,
    // while keeping every `Box<HardwareStream>` alive at its exact heap address
    // through `drop(ds)` (COM Release) in case an in-flight callback is still
    // reading it.
    HARDWARE.store(std::ptr::null_mut(), Ordering::Release);
    // SAFETY: `ds` is still live; its stop/dispose are idempotent, so repeating
    // what the client already asked for is harmless.
    let stopped = unsafe { ds.stop() };
    // SAFETY: as above.
    let disposed = unsafe { ds.dispose_buffers() };
    log.info(&format!(
        "disconnect cleanup: stop={stopped}, dispose={disposed}"
    ));
    drop(_clear_hardware);
    drop(ds);
    drop(stream);
    drop(retired);
    drop(device_lock);
    result
}
/// Mutex-name key for a hardware driver. FNV-1a over the case-folded name:
/// unlike std's `DefaultHasher` it is fixed, so an old host still cleaning up
/// and a new one built by a different compiler agree on the same lock.
fn device_key(name: &str) -> u64 {
    name.to_lowercase()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0100_0000_01b3)
        })
}

struct DeviceLock(HANDLE);
impl DeviceLock {
    fn acquire(name: &str) -> Result<Self, String> {
        let h = marquee_asio_shared::volume::create_user_mutex(&format!(
            "Local\\MarqueeHardware-{:016x}",
            device_key(name)
        ));
        // SAFETY: `h` is a valid mutex handle when non-null and is closed on error or in `Drop`.
        unsafe {
            if h.is_null() {
                return Err("create hardware ownership mutex".into());
            }
            let r = WaitForSingleObject(h, 10000);
            if r != WAIT_OBJECT_0 && r != WAIT_ABANDONED {
                CloseHandle(h);
                return Err("previous audio session has not released the hardware".into());
            }
            Ok(Self(h))
        }
    }
}
impl Drop for DeviceLock {
    fn drop(&mut self) {
        // SAFETY: we own the mutex (acquire waited for it) and release it on the
        // thread that took it: serve() holds the lock as a local to its end.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delayed_nonzero_audio_survives_handoff_and_slot_wrap() {
        // The previous one-period pipeline lost these buffers at 64 and 256
        // frames. Check actual stereo samples, not just callback counts.
        for frames in [64, 256, 1024] {
            let producer = Mapping::open(&unique_name(), true, frames).unwrap();
            producer.block().running.store(1, Ordering::Release);
            let consumer = producer.clone();
            let worker = std::thread::spawn(move || {
                for sequence in 0..48u64 {
                    unsafe {
                        WaitForSingleObject(consumer.event, 2000);
                    }
                    let slot = next_request(consumer.block()).unwrap();
                    unsafe {
                        let p = &mut *slot.payload.get();
                        assert_eq!(p.sequence, sequence);
                        assert_eq!(p.index, 1 - (sequence & 1) as i32);
                        assert_eq!(p.position, sequence * frames as u64);
                        if sequence % 8 == 0 {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        for ch in 0..2 {
                            for i in 0..frames as usize {
                                p.samples[ch][i] = ((sequence * frames as u64 + i as u64) as i32
                                    + 1)
                                    * if ch == 0 { 32767 } else { -32767 };
                            }
                        }
                        slot.state.store(DONE, Ordering::Release);
                        SetEvent(consumer.completed);
                    }
                }
            });
            for sequence in 0..48u64 {
                unsafe {
                    let slot = request_audio(
                        &producer,
                        sequence,
                        1 - (sequence & 1) as i32,
                        sequence * frames as u64,
                        123,
                        Duration::from_secs(2),
                    )
                    .unwrap();
                    let p = &*slot.payload.get();
                    for ch in 0..2 {
                        let mut pcm = vec![0i32; frames as usize];
                        encode(
                            Some(p.samples[ch][..frames as usize].as_ptr()),
                            pcm.as_mut_ptr().cast(),
                            frames as usize,
                            18,
                        );
                        for (i, sample) in pcm.iter().enumerate() {
                            assert_eq!(
                                *sample,
                                ((sequence * frames as u64 + i as u64) as i32 + 1)
                                    * if ch == 0 { 32767 } else { -32767 }
                            );
                        }
                    }
                    slot.state.store(FREE, Ordering::Release);
                }
            }
            worker.join().unwrap();
        }
    }

    #[test]
    fn disconnect_wakes_hardware_without_waiting_for_game() {
        let producer = Mapping::open(&unique_name(), true, 64).unwrap();
        producer.block().running.store(1, Ordering::Release);
        let consumer = producer.clone();
        let worker = std::thread::spawn(move || {
            unsafe {
                WaitForSingleObject(consumer.event, 2000);
            }
            let slot = next_request(consumer.block()).unwrap();
            consumer.cancel();
            // Simulate a killed client: it never publishes DONE.
            assert_eq!(slot.state.load(Ordering::Acquire), FILLING);
        });
        let start = Instant::now();
        assert!(unsafe { request_audio(&producer, 0, 0, 0, 0, Duration::from_secs(2)) }.is_none());
        worker.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn timed_out_callback_retains_storage_until_it_finishes() {
        let producer = Mapping::open(&unique_name(), true, 64).unwrap();
        producer.block().running.store(1, Ordering::Release);
        let consumer = producer.clone();
        let (claimed_tx, claimed_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            unsafe {
                WaitForSingleObject(consumer.event, 2000);
            }
            let slot = next_request(consumer.block()).unwrap();
            claimed_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            unsafe {
                (*slot.payload.get()).samples[0][0] = 123;
            }
            slot.state.store(DONE, Ordering::Release);
        });
        assert!(
            unsafe { request_audio(&producer, 0, 0, 0, 0, Duration::from_millis(100)) }.is_none()
        );
        claimed_rx.recv().unwrap();
        assert!(
            unsafe { request_audio(&producer, SLOTS as u64, 0, 0, 0, Duration::ZERO) }.is_none()
        );
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(
            producer.block().slots[0].state.load(Ordering::Acquire),
            DONE
        );
    }
    #[test]
    fn coalesced_notifications_drain_shared_slots_in_order() {
        let name = unique_name();
        let producer = Mapping::open(&name, true, 64).unwrap();
        let consumer = Mapping::open(&name, false, 0).unwrap();
        for (index, seq) in [(3, 10), (0, 11)] {
            let slot = &producer.block().slots[index];
            slot.sequence.store(seq, Ordering::Relaxed);
            unsafe {
                (*slot.payload.get()).sequence = seq;
                (*slot.payload.get()).samples[0][0] = 123;
            }
            slot.state.store(READY, Ordering::Release);
            producer.wake();
        }
        assert_eq!(
            unsafe { WaitForSingleObject(consumer.event, 100) },
            WAIT_OBJECT_0
        );
        for expected in [10, 11] {
            let slot = next_request(consumer.block()).unwrap();
            assert_eq!(unsafe { (*slot.payload.get()).sequence }, expected);
            assert_eq!(unsafe { (*slot.payload.get()).samples[0][0] }, 123);
            slot.state.store(DONE, Ordering::Release);
        }
        assert!(next_request(consumer.block()).is_none());
        // Both posts were coalesced, yet neither buffer was lost.
        assert_eq!(
            unsafe { WaitForSingleObject(consumer.event, 0) },
            WAIT_TIMEOUT
        );
    }
    #[test]
    fn late_writer_cannot_be_reused_or_read() {
        let state = AtomicU32::new(FILLING);
        assert!(state
            .compare_exchange(DONE, READING, Ordering::AcqRel, Ordering::Relaxed)
            .is_err());
        assert!(!matches!(
            state.load(Ordering::Acquire),
            FREE | DONE | READY
        ));
    }
    #[test]
    fn device_key_is_stable_and_case_insensitive() {
        // Pinned: a changed key splits old and new hosts onto different locks.
        assert_eq!(device_key(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(device_key("a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(
            device_key("Focusrite USB ASIO"),
            device_key("focusrite usb asio")
        );
    }

    #[test]
    fn prune_keeps_the_newest_host_logs() {
        let dir = std::env::temp_dir().join(format!("marquee-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..5u64 {
            let p = dir.join(format!("asio-host-{i}.log"));
            std::fs::write(&p, "x").unwrap();
            let t = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000 + i);
            std::fs::File::options()
                .write(true)
                .open(&p)
                .unwrap()
                .set_modified(t)
                .unwrap();
        }
        std::fs::write(dir.join("asio-driver.log"), "x").unwrap();
        prune_host_logs(&dir, 3);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["asio-driver.log", "asio-host-3.log", "asio-host-4.log"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hardware_pcm_conversion_and_silence() {
        let samples = [i32::MIN, 0, i32::MAX];
        let mut out = [0i16; 3];
        unsafe {
            encode(Some(samples.as_ptr()), out.as_mut_ptr().cast(), 3, 16);
        }
        assert_eq!(out, [i16::MIN, 0, i16::MAX]);
        unsafe {
            encode(None, out.as_mut_ptr().cast(), 3, 16);
        }
        assert_eq!(out, [0; 3]);
        let mut packed = [0i32; 3];
        unsafe {
            encode(Some(samples.as_ptr()), packed.as_mut_ptr().cast(), 3, 27);
        }
        assert_eq!(packed, [-8388608, 0, 8388607]);
    }

    #[test]
    fn position_vtable_reads_atomic_sample_position_and_timestamp() {
        let pos = Position::new();
        pos.position.store(0x0123_4567_89ab_cdef, Ordering::Release);
        pos.timestamp
            .store(0xfedc_ba98_7654_3210, Ordering::Release);
        let mut s = AsioSamples::default();
        let mut t = AsioTimeStamp::default();
        let rc = unsafe {
            crate::asio_out::call_get_sample_position(
                Arc::as_ptr(&pos) as *mut c_void,
                &mut s,
                &mut t,
            )
        };
        assert_eq!(rc, ASE_OK);
        assert_eq!(s.to_u64(), 0x0123_4567_89ab_cdef);
        assert_eq!(t.to_u64(), 0xfedc_ba98_7654_3210);
    }
}
