//! The loopback mirror bus: a second audio endpoint OBS (or anything else) can
//! capture from.
//!
//! A shared-mode `IAudioClient` plays back whatever the ASIO route's loopback tap
//! pushes into its ring, so capture never touches the primary output. Shared mode
//! is deliberate: it leaves the endpoint usable by other apps, and
//! `AUTOCONVERTPCM` handles the mirror device's own rate — which is why this
//! always negotiates stereo float32 and never has to match the device natively.
//!
//! This is the only WASAPI code in the driver. There is deliberately no WASAPI
//! *primary* render path: driving the game's ASIO `bufferSwitch` from a WASAPI
//! device means bridging two clock domains, and bm2dx's callback can stall ~10 ms
//! against a much shorter device period, so it glitches however it is paced. The
//! primary route is always a downstream ASIO driver (see `asio_out.rs`); for
//! WASAPI output the game's own native path (`-iidxsounddevice wasapi`) is the
//! correct answer.

use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
    WaitForSingleObject,
};

use crate::logging::Logger;
use crate::ring::SpscRing;

const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
/// Stereo float32 — the only layout the mirror uses (see the module docs).
const CHANNELS: u16 = 2;
const BYTES_PER_SAMPLE: usize = 4;

/// Stereo float32 frames (`[left, right]`) feeding the OBS mirror stream.
/// Lock-free: the producer (the downstream driver's realtime tap) and the
/// mirror thread never wait on each other. Whole frames, so a drop on a full
/// ring loses a frame rather than swapping the channels after it.
pub type MirrorRing = Arc<SpscRing<[f32; 2]>>;

/// A standalone shared-mode WASAPI "loopback" stream: it plays whatever is
/// pushed into its ring to a device OBS (or anything) can capture. This is the
/// sink for the ASIO route's loopback tap.
pub struct LoopbackHandle {
    running: Arc<std::sync::atomic::AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for LoopbackHandle {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Start a standalone loopback stream on `device_id`, returning its handle and
/// the ring to push stereo frames into (~0.4 s capacity).
pub fn start_loopback(
    device_id: String,
    sample_rate: u32,
    log: Arc<Logger>,
) -> Result<(LoopbackHandle, MirrorRing), String> {
    let cap = ((sample_rate as usize).saturating_mul(2) / 5).clamp(2048, usize::MAX / 2); // frames
    let ring: MirrorRing = Arc::new(SpscRing::new(cap));
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let (tx, rx) = channel::<Result<(), String>>();
    let ring_thread = ring.clone();
    let running_thread = running.clone();
    let handle = std::thread::Builder::new()
        .name("marquee-asio-loopback".into())
        .spawn(move || {
            mirror_thread(device_id, sample_rate, ring_thread, log, running_thread, tx);
        })
        .map_err(|e| format!("spawn loopback thread: {e}"))?;
    match rx.recv() {
        Ok(Ok(())) => Ok((
            LoopbackHandle {
                running,
                handle: Some(handle),
            },
            ring,
        )),
        Ok(Err(e)) => {
            running.store(false, Ordering::Release);
            let _ = handle.join();
            Err(e)
        }
        Err(_) => {
            running.store(false, Ordering::Release);
            let _ = handle.join();
            Err("loopback thread exited during init".into())
        }
    }
}

fn ctx<T>(r: windows::core::Result<T>, what: &str) -> Result<T, String> {
    r.map_err(|e| format!("{what}: {e}"))
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct EventHandle(HANDLE);
impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: EventHandle owns the event handle it wraps and closes it once.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

struct OpenedClient {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: EventHandle,
    buffer_frames: u32,
}

// Shared-mode auto-conversion flags: let the Windows audio engine resample our
// rate/format to the device mix format, so shared mode works at any game rate.
const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;

unsafe fn try_open_shared(device: &IMMDevice, sample_rate: u32) -> Result<OpenedClient, String> {
    let fmt = float32_format(sample_rate);
    let pfmt = fmt.as_ptr() as *const WAVEFORMATEX;
    let client: IAudioClient = ctx(device.Activate(CLSCTX_ALL, None), "Activate")?;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if let Err(e) = client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, pfmt, None) {
        let hr = e.code().0;
        return Err(format!(
            "Initialize shared: 0x{:08X}{}",
            hr as u32,
            hr_hint(hr)
        ));
    }
    finalize_client(client)
}

/// Human-readable hint for the WASAPI HRESULTs a shared-mode open can return.
fn hr_hint(hr: i32) -> &'static str {
    match hr as u32 {
        0x8889_000F => " (device in use — another app, e.g. Voicemeeter, is holding it)",
        0x8889_0008 => " (unsupported format for this mode)",
        _ => "",
    }
}

unsafe fn finalize_client(client: IAudioClient) -> Result<OpenedClient, String> {
    let event = EventHandle(ctx(
        CreateEventW(None, false, false, PCWSTR::null()),
        "CreateEventW",
    )?);
    ctx(client.SetEventHandle(event.0), "SetEventHandle")?;
    let buffer_frames = ctx(client.GetBufferSize(), "GetBufferSize")?;
    let render: IAudioRenderClient = ctx(client.GetService(), "GetService")?;

    // Preload one silent buffer so the endpoint has valid data the moment the
    // stream starts, giving the drain loop a one-period head start.
    {
        let bytes_per_frame = CHANNELS as usize * BYTES_PER_SAMPLE;
        let data = ctx(render.GetBuffer(buffer_frames), "GetBuffer (preroll)")?;
        std::ptr::write_bytes(data, 0, buffer_frames as usize * bytes_per_frame);
        ctx(
            render.ReleaseBuffer(buffer_frames, 0),
            "ReleaseBuffer (preroll)",
        )?;
    }

    ctx(client.Start(), "Start")?;

    Ok(OpenedClient {
        client,
        render,
        event,
        buffer_frames,
    })
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

struct MmcssGuard(Option<HANDLE>);
impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            // SAFETY: `h` came from `AvSetMmThreadCharacteristicsW` on this thread.
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(h);
            }
        }
    }
}

unsafe fn open_mirror_device(
    device_id: &str,
    sample_rate: u32,
    log: &Logger,
) -> Result<OpenedClient, String> {
    let enumerator: IMMDeviceEnumerator = ctx(
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL),
        "mirror CoCreateInstance",
    )?;
    let device: IMMDevice = if device_id.is_empty() {
        ctx(
            enumerator.GetDefaultAudioEndpoint(eRender, eConsole),
            "mirror default endpoint",
        )?
    } else {
        let wid = wide(device_id);
        ctx(
            enumerator.GetDevice(PCWSTR(wid.as_ptr())),
            "mirror GetDevice",
        )?
    };
    let name = device_friendly_name(&device);
    // The mirror is always shared mode so OBS (and anything else) can also read
    // the endpoint; AUTOCONVERT handles the mirror device's own rate.
    let opened = try_open_shared(&device, sample_rate)?;
    log.info(&format!(
        "mirror running on '{name}' (shared, {} frames)",
        opened.buffer_frames
    ));
    Ok(opened)
}

fn mirror_thread(
    device_id: String,
    sample_rate: u32,
    ring: MirrorRing,
    log: Arc<Logger>,
    running: Arc<std::sync::atomic::AtomicBool>,
    tx: Sender<Result<(), String>>,
) {
    // SAFETY: `CoInitializeEx` initializes COM on this thread cleanly; `ComGuard`
    // only calls `CoUninitialize` if `CoInitializeEx` succeeded.
    let _com = ComGuard(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() });
    // SAFETY: COM is initialized on this thread for the duration of `_com`.
    let initial = unsafe { open_mirror_device(&device_id, sample_rate, &log) };
    let mut opened = match initial {
        Ok(o) => {
            let _ = tx.send(Ok(()));
            o
        }
        Err(e) => {
            let _ = tx.send(Err(e));
            return;
        }
    };
    // SAFETY: local `task_index` outlives the call; reverted by `_av` Drop on this thread.
    let _av = MmcssGuard(unsafe {
        let mut task_index: u32 = 0;
        AvSetMmThreadCharacteristicsW(PCWSTR(wide("Pro Audio").as_ptr()), &mut task_index).ok()
    });

    const MAX_RECONNECT_FAILURES: u32 = 10;
    let mut failures = 0u32;
    let mut trimmed_total = 0u64;
    let mut underflow_total = 0u64;

    loop {
        let mut rendered_any = false;
        // SAFETY: `opened` holds live WASAPI interfaces initialized on this thread.
        let res = unsafe {
            run_mirror_loop(
                &opened,
                sample_rate,
                &ring,
                &running,
                &mut trimmed_total,
                &mut underflow_total,
                &mut rendered_any,
            )
        };
        // SAFETY: `opened.client` is valid until `opened` drops below.
        unsafe {
            let _ = opened.client.Stop();
        }
        if !running.load(Ordering::Acquire) || res.is_ok() {
            break;
        }
        if rendered_any {
            failures = 0;
        }
        let Err(e) = res else { break };
        drop(opened);
        loop {
            failures += 1;
            log.error(&format!(
                "mirror stream interrupted (attempt {failures}/{MAX_RECONNECT_FAILURES}): {e}"
            ));
            if failures >= MAX_RECONNECT_FAILURES {
                if trimmed_total > 0 || underflow_total > 0 {
                    log.info(&format!(
                        "mirror stats: trimmed_frames={trimmed_total}, underflow_frames={underflow_total}"
                    ));
                }
                return;
            }
            for _ in 0..5 {
                if !running.load(Ordering::Acquire) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            // SAFETY: COM remains initialized on this thread via `_com`.
            let reopened = unsafe { open_mirror_device(&device_id, sample_rate, &log) };
            match reopened {
                Ok(new_opened) => {
                    opened = new_opened;
                    break;
                }
                Err(reopen_err) => {
                    log.error(&format!("mirror reopen failed: {reopen_err}"));
                }
            }
        }
    }
    if trimmed_total > 0 || underflow_total > 0 {
        log.info(&format!(
            "mirror stats: trimmed_frames={trimmed_total}, underflow_frames={underflow_total}"
        ));
    }
}

unsafe fn run_mirror_loop(
    opened: &OpenedClient,
    sample_rate: u32,
    ring: &MirrorRing,
    running: &Arc<std::sync::atomic::AtomicBool>,
    trimmed_total: &mut u64,
    underflow_total: &mut u64,
    rendered_any: &mut bool,
) -> Result<(), String> {
    let total = opened.buffer_frames;
    let mut pop = vec![[0f32; 2]; total as usize];
    let mut discard = [[0f32; 2]; 256];
    let high_water = ((sample_rate as usize) * 80 / 1000).max(total as usize * 3);
    while running.load(Ordering::Acquire) {
        let wait = WaitForSingleObject(opened.event.0, 200);
        if !running.load(Ordering::Acquire) {
            break;
        }
        if wait != WAIT_OBJECT_0 {
            continue;
        }
        let padding = ctx(
            opened.client.GetCurrentPadding(),
            "mirror GetCurrentPadding",
        )?;
        let avail = total.saturating_sub(padding);
        if avail == 0 {
            continue;
        }
        let n = avail as usize; // frames, <= total = pop.len()
        let target = (high_water / 2).max(n);
        let queued = ring.len();
        if queued > high_water {
            let mut to_trim = queued - target;
            while to_trim > 0 {
                let chunk = to_trim.min(discard.len());
                let trimmed = ring.pop(&mut discard[..chunk]);
                if trimmed == 0 {
                    break;
                }
                *trimmed_total += trimmed as u64;
                to_trim -= trimmed;
            }
        }
        let got = ring.pop(&mut pop[..n]);
        if got < n {
            *underflow_total += (n - got) as u64;
        }
        for s in pop[got..n].iter_mut() {
            *s = [0.0; 2]; // underflow → silence
        }
        let data = ctx(opened.render.GetBuffer(avail), "mirror GetBuffer")?;
        // The ring and the stream are both stereo f32 ([f32; 2] has no padding),
        // so this is a straight copy of `avail` frames into the buffer
        // GetBuffer sized for exactly that many.
        std::ptr::copy_nonoverlapping(
            pop.as_ptr() as *const u8,
            data,
            n * CHANNELS as usize * BYTES_PER_SAMPLE,
        );
        ctx(
            opened.render.ReleaseBuffer(avail, 0),
            "mirror ReleaseBuffer",
        )?;
        *rendered_any = true;
    }
    Ok(())
}

/// Serialize a stereo-float32 `WAVEFORMATEX` into a byte buffer (kept alive by
/// the caller while `Initialize` runs).
fn float32_format(rate: u32) -> Vec<u8> {
    let bits = (BYTES_PER_SAMPLE * 8) as u16;
    let block_align = CHANNELS * BYTES_PER_SAMPLE as u16;
    let wfx = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS,
        nSamplesPerSec: rate,
        nAvgBytesPerSec: rate * block_align as u32,
        nBlockAlign: block_align,
        wBitsPerSample: bits,
        cbSize: 0,
    };
    let p = &wfx as *const WAVEFORMATEX as *const u8;
    // SAFETY: `p` points at a live local of exactly this size, and WAVEFORMATEX
    // is packed(1) with integer fields, so every byte is initialized (no padding).
    unsafe { std::slice::from_raw_parts(p, std::mem::size_of::<WAVEFORMATEX>()).to_vec() }
}

unsafe fn device_friendly_name(device: &IMMDevice) -> String {
    use windows::Win32::Foundation::PROPERTYKEY;
    use windows::Win32::System::Com::StructuredStorage::{PropVariantToStringAlloc, PROPVARIANT};
    use windows::Win32::System::Com::STGM_READ;

    // PKEY_Device_FriendlyName {a45c254e-df1c-4efd-8020-67d146a850e0}, pid 14.
    let key = PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    let store = match device.OpenPropertyStore(STGM_READ) {
        Ok(s) => s,
        Err(_) => return "Unknown device".into(),
    };
    let value: PROPVARIANT = match store.GetValue(&key) {
        Ok(v) => v,
        Err(_) => return "Unknown device".into(),
    };
    match PropVariantToStringAlloc(&value) {
        Ok(pw) if !pw.is_null() => {
            let s = pw.to_string().unwrap_or_else(|_| "Unknown device".into());
            CoTaskMemFree(Some(pw.0 as *const _));
            s
        }
        _ => "Unknown device".into(),
    }
}
