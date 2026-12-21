//! The sound thread owns the cue bank, the mixer and a stream on the default
//! output device. Windows uses shared-mode WASAPI. Linux loads `libpulse-simple`
//! at runtime for PipeWire (pipewire-pulse) or PulseAudio, falling back to
//! ALSA's default PCM. Neither Linux library is required to start the launcher.
//!
//! Why WASAPI here: `PlaySoundW` plays one sound at a time (a tick would cut
//! off the launch sound), and the pure-Rust audio crates bring a dependency
//! tree for what is one small render loop. The `windows` crate is already in
//! the build (marquee-asio-admin uses it for endpoint enumeration), so this
//! costs a few COM interface stubs, not a new dependency.
//!
//! The stream is opened by the first sound and closed again after
//! [`IDLE_CLOSE`] of silence. At game launch or when sounds are turned off,
//! [`Output::close`] asks the thread to finish or fade out, drain the tail,
//! and release the stream. If a device can't be opened or goes away mid-sound,
//! we retry on the next sound, at most once every [`RETRY_AFTER`].

use super::Cue;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Close the stream after this long with nothing playing. Long enough that
/// browsing doesn't reopen it at every pause, short enough that it isn't
/// holding the device (or keeping Windows from sleeping) for long.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
const IDLE_CLOSE: Duration = Duration::from_secs(10);

/// After a failed open (or a lost device), don't try again for this long.
#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
const RETRY_AFTER: Duration = Duration::from_secs(5);

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
enum Cmd {
    Play(Cue, f32),
    /// Finish within this long (fading out what's left), then close.
    Close(Duration),
}

pub(crate) struct Output {
    tx: Sender<Cmd>,
}

impl Output {
    /// Start the sound thread (it renders the cue bank, then waits). `None`
    /// if the thread can't be started or the platform has no backend.
    pub(crate) fn spawn() -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        if !cfg!(any(windows, target_os = "linux")) {
            return None;
        }
        let spawned = std::thread::Builder::new()
            .name("ui-sounds".into())
            .spawn(move || imp::run(rx));
        match spawned {
            Ok(_) => Some(Self { tx }),
            Err(e) => {
                log::warn!(target: "sound", "couldn't start the sound thread: {e}");
                None
            }
        }
    }

    pub(crate) fn play(&self, cue: Cue, gain: f32) {
        let _ = self.tx.send(Cmd::Play(cue, gain));
    }

    pub(crate) fn close(&self, within: Duration) {
        let _ = self.tx.send(Cmd::Close(within));
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub(super) fn run(_rx: std::sync::mpsc::Receiver<super::Cmd>) {}
}

#[cfg(windows)]
mod imp {
    use super::super::mixer::{Mixer, CUT_FADE};
    use super::super::synth;
    use super::super::Cue;
    use super::{Cmd, IDLE_CLOSE, RETRY_AFTER};
    use std::sync::mpsc::{Receiver, TryRecvError};
    use std::sync::Arc;
    use std::time::Instant;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator,
        MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
        AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    const CHANNELS: usize = 2;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
    /// Let the audio engine convert our 48 kHz stereo float to the device's
    /// own format, whatever it is.
    const AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
    const AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;
    /// The stream buffer, in 100 ns units: 20 ms. Ample for a render thread
    /// that does nothing else, and short enough that a sound starts promptly.
    const BUFFER_HNS: i64 = 200_000;
    /// The render loop wakes at least this often (ms) even without the
    /// stream's event, to read commands.
    const WAKE_MS: u32 = 50;
    /// How long to keep feeding silence after the last sample of a closing
    /// sound was written: the stream buffer (20 ms) plus the audio engine's
    /// own period and a margin, so the tail is heard before the stream stops.
    const DRAIN: std::time::Duration = std::time::Duration::from_millis(80);

    struct Bank(Vec<Arc<[f32]>>);

    impl Bank {
        fn render() -> Self {
            Self(
                Cue::ALL
                    .iter()
                    .map(|&c| Arc::from(synth::render(synth::recipe(c))))
                    .collect(),
            )
        }
        fn get(&self, cue: Cue) -> Arc<[f32]> {
            self.0[cue.index()].clone()
        }
    }

    pub(super) fn run(rx: Receiver<Cmd>) {
        raise_priority();
        let bank = Bank::render();
        // SAFETY: no pointer arguments; a fresh thread, so COM isn't yet
        // initialized in another mode. Balanced by the CoUninitialize below.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let mut mixer = Mixer::default();
        let mut retry_at: Option<Instant> = None;
        // Log the first failure of a run of them, not every one.
        let mut quiet_failures = false;
        while let Ok(cmd) = rx.recv() {
            // Closed already: a close has nothing to do.
            let Cmd::Play(cue, gain) = cmd else { continue };
            if retry_at.is_some_and(|t| Instant::now() < t) {
                continue;
            }
            // SAFETY: COM is initialized on this thread (above).
            let stream = match unsafe { Stream::open() } {
                Ok(s) => s,
                Err(e) => {
                    if !quiet_failures {
                        log::info!(target: "sound", "no output for interface sounds: {e}");
                        quiet_failures = true;
                    }
                    retry_at = Some(Instant::now() + RETRY_AFTER);
                    continue;
                }
            };
            quiet_failures = false;
            retry_at = None;
            mixer.play(cue, bank.get(cue), gain);
            // SAFETY: `stream` was opened on this thread and is used only here.
            let end = unsafe { pump(&stream, &rx, &mut mixer, &bank) };
            mixer.clear();
            drop(stream);
            match end {
                Ok(End::Closed) => {}
                Ok(End::Hangup) => break,
                Err(e) => {
                    log::info!(target: "sound", "interface sound output lost: {e}");
                    retry_at = Some(Instant::now() + RETRY_AFTER);
                }
            }
        }
        if com.is_ok() {
            // SAFETY: balances the successful CoInitializeEx; every COM object
            // made on this thread has been dropped.
            unsafe { CoUninitialize() };
        }
    }

    fn raise_priority() {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        };
        // SAFETY: the pseudo-handle for this thread; flags only.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
    }

    enum End {
        /// Idle, or asked to close: the stream is released.
        Closed,
        /// The UI side is gone (the app is exiting).
        Hangup,
    }

    /// The stream's wake-up event, closed after the client is released.
    struct Event(HANDLE);

    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: the handle is owned by this guard and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    struct Stream {
        client: IAudioClient,
        render: IAudioRenderClient,
        event: Event,
        frames: u32,
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            // SAFETY: the client belongs to this stream. The COM objects are
            // released when the fields drop, after this, and the event last.
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }

    impl Stream {
        /// Open and start a shared-mode stream on the default output device.
        unsafe fn open() -> windows::core::Result<Self> {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let block = (CHANNELS * 4) as u16;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
                nChannels: CHANNELS as u16,
                nSamplesPerSec: synth::RATE,
                nAvgBytesPerSec: synth::RATE * block as u32,
                nBlockAlign: block,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                BUFFER_HNS,
                0,
                &format,
                None,
            )?;
            let event = Event(CreateEventW(None, false, false, PCWSTR::null())?);
            client.SetEventHandle(event.0)?;
            let frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let _ = render.GetBuffer(frames)?;
            render.ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
            client.Start()?;
            Ok(Self {
                client,
                render,
                event,
                frames,
            })
        }
    }

    /// Feed the stream until it has been idle for `IDLE_CLOSE`, or a close
    /// asked for has run its course.
    unsafe fn pump(
        s: &Stream,
        rx: &Receiver<Cmd>,
        mixer: &mut Mixer,
        bank: &Bank,
    ) -> windows::core::Result<End> {
        let mut scratch = vec![0f32; s.frames as usize * CHANNELS];
        let mut quiet_since: Option<Instant> = None;
        let mut close_at: Option<Instant> = None;
        let mut cut = false;
        let mut drain_since: Option<Instant> = None;
        loop {
            loop {
                match rx.try_recv() {
                    Ok(Cmd::Play(cue, gain)) => {
                        // Sounds again (re-enabled): the close is off.
                        close_at = None;
                        drain_since = None;
                        cut = false;
                        mixer.play(cue, bank.get(cue), gain);
                    }
                    Ok(Cmd::Close(within)) => {
                        let at = Instant::now() + within;
                        close_at = Some(close_at.map_or(at, |c| c.min(at)));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(End::Hangup),
                }
            }
            let now = Instant::now();
            if mixer.is_idle() {
                if close_at.is_some() {
                    // Everything has been written, but the last of it is
                    // still in the stream buffer and the audio engine:
                    // stopping now would clip the end of the sound.
                    let since = *drain_since.get_or_insert(now);
                    if now.duration_since(since) >= DRAIN {
                        return Ok(End::Closed);
                    }
                }
                let since = *quiet_since.get_or_insert(now);
                if now.duration_since(since) >= IDLE_CLOSE {
                    return Ok(End::Closed);
                }
            } else {
                quiet_since = None;
                if !cut && close_at.is_some_and(|at| now >= at) {
                    // Cut short what's left, without a click; closes once
                    // the fade has played out.
                    mixer.fade_all(CUT_FADE);
                    cut = true;
                }
            }

            let padding = s.client.GetCurrentPadding()?;
            let avail = s.frames.saturating_sub(padding);
            if avail > 0 {
                if mixer.is_idle() {
                    let _ = s.render.GetBuffer(avail)?;
                    s.render
                        .ReleaseBuffer(avail, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
                } else {
                    let n = avail as usize * CHANNELS;
                    mixer.render(&mut scratch[..n], CHANNELS);
                    let data = s.render.GetBuffer(avail)?;
                    std::ptr::copy_nonoverlapping(scratch.as_ptr() as *const u8, data, n * 4);
                    s.render.ReleaseBuffer(avail, 0)?;
                }
            }
            WaitForSingleObject(s.event.0, if drain_since.is_some() { 10 } else { WAKE_MS });
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use super::super::mixer::{Mixer, CUT_FADE};
    use super::super::{synth, Cue};
    use super::{Cmd, IDLE_CLOSE, RETRY_AFTER};
    use std::ffi::{c_char, c_long, c_ulong, c_void, CStr};
    use std::ptr;
    use std::sync::mpsc::{Receiver, TryRecvError};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    const CHANNELS: usize = 2;
    const FRAMES: usize = synth::RATE as usize / 100; // 10 ms per blocking write
    type Bank = [Arc<[f32]>; Cue::ALL.len()];

    fn render_bank() -> Bank {
        Cue::ALL.map(|cue| Arc::from(synth::render(synth::recipe(cue))))
    }

    pub(super) fn run(rx: Receiver<Cmd>) {
        let bank = render_bank();
        let mut mixer = Mixer::default();
        let mut retry_at = None;
        let mut quiet_failures = false;
        while let Ok(cmd) = rx.recv() {
            let Cmd::Play(cue, gain) = cmd else { continue };
            if retry_at.is_some_and(|at| Instant::now() < at) {
                continue;
            }
            let sink = match open() {
                Ok(sink) => sink,
                Err(e) => {
                    if !quiet_failures {
                        log::info!(target: "sound", "no output for interface sounds: {e}");
                        quiet_failures = true;
                    }
                    retry_at = Some(Instant::now() + RETRY_AFTER);
                    continue;
                }
            };
            quiet_failures = false;
            mixer.play(cue, bank[cue.index()].clone(), gain);
            let end = pump(sink, &rx, &mut mixer, &bank, Instant::now);
            mixer.clear();
            match end {
                Ok(End::Closed) => retry_at = None,
                Ok(End::Hangup) => break,
                Err(e) => {
                    log::info!(target: "sound", "interface sound output lost: {e}");
                    retry_at = Some(Instant::now() + RETRY_AFTER);
                }
            }
        }
    }

    trait Sink {
        fn write(&mut self, pcm: &[f32]) -> Result<(), String>;
        fn drain(&mut self) -> Result<(), String>;
    }

    fn open() -> Result<Box<dyn Sink>, String> {
        match Pulse::open() {
            Ok(pulse) => Ok(Box::new(pulse)),
            Err(pulse) => match Alsa::open() {
                Ok(alsa) => Ok(Box::new(alsa)),
                Err(alsa) => Err(format!("{pulse}, {alsa}")),
            },
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum End {
        Closed,
        Hangup,
    }

    // Own the sink so every exit, including a failed write, releases the device.
    fn pump(
        mut sink: Box<dyn Sink + '_>,
        rx: &Receiver<Cmd>,
        mixer: &mut Mixer,
        bank: &Bank,
        now: impl Fn() -> Instant,
    ) -> Result<End, String> {
        let mut scratch = [0.0; FRAMES * CHANNELS];
        let mut quiet_since = None;
        let mut close_at: Option<Instant> = None;
        let mut drained = false;
        let mut queued_until = now();
        loop {
            loop {
                match rx.try_recv() {
                    Ok(Cmd::Play(cue, gain)) => {
                        close_at = None;
                        mixer.play(cue, bank[cue.index()].clone(), gain);
                    }
                    Ok(Cmd::Close(within)) => {
                        let at = now() + within;
                        close_at = Some(close_at.map_or(at, |c| c.min(at)));
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(End::Hangup),
                }
            }
            let current = now();
            let mut frames = FRAMES;
            if mixer.is_idle() {
                let since = *quiet_since.get_or_insert(current);
                if close_at.is_some() || current.duration_since(since) >= IDLE_CLOSE {
                    if drained {
                        return Ok(End::Closed);
                    }
                    sink.drain()?;
                    drained = true;
                    // A Play queued during the blocking drain cancels the close.
                    continue;
                }
            } else {
                quiet_since = None;
                if close_at.is_some_and(|at| current >= at) {
                    mixer.fade_all(CUT_FADE);
                    frames = CUT_FADE;
                }
            }

            // Keep feeding silence between cues so short ticks clear the
            // server's prebuffer and the next cue doesn't hit an underrun.
            let pcm = &mut scratch[..frames * CHANNELS];
            mixer.render(pcm, CHANNELS);
            sink.write(pcm)?;
            drained = false;

            // Blocking audio writes normally pace us. A virtual PCM (e.g.
            // ALSA null) can accept unlimited data, so bound the lead there.
            queued_until = queued_until.max(current)
                + Duration::from_secs_f64(frames as f64 / synth::RATE as f64);
            if let Some(wait) =
                queued_until.checked_duration_since(now() + Duration::from_millis(40))
            {
                std::thread::sleep(wait);
            }
        }
    }

    // Keep the dlopen reference alive until the stream's Drop has finished.
    struct Library(*mut c_void);

    impl Library {
        fn open(name: &CStr) -> Result<Self, String> {
            // SAFETY: name is NUL-terminated and the flags are valid for dlopen.
            let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
            if handle.is_null() {
                Err(format!("couldn't load {name:?}"))
            } else {
                Ok(Self(handle))
            }
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: this guard owns one successful dlopen, released only here.
            unsafe { libc::dlclose(self.0) };
        }
    }

    // Declare each C function next to its symbol name. Resolve the whole
    // table before opening a stream, including its cleanup functions.
    macro_rules! audio_api {
        ($api:ident, $soname:literal, { $($name:ident: $signature:ty,)+ }) => {
            struct $api {
                _lib: Library,
                $($name: $signature,)+
            }

            impl $api {
                fn load() -> Result<Self, String> {
                    let lib = Library::open($soname)?;
                    Ok(Self {
                        $($name: {
                            let name = concat!(stringify!($name), "\0");
                            // SAFETY: lib is open and the symbol name ends in NUL.
                            let ptr = unsafe { libc::dlsym(lib.0, name.as_ptr().cast()) };
                            if ptr.is_null() {
                                return Err(format!("missing {}", stringify!($name)));
                            }
                            // SAFETY: the declarations below match the C headers.
                            // POSIX permits this cast and the table retains lib.
                            unsafe { std::mem::transmute::<*mut c_void, $signature>(ptr) }
                        },)+
                        _lib: lib,
                    })
                }
            }
        };
    }

    // pulse/sample.h, pulse/def.h and pulse/simple.h
    const PA_SAMPLE_FLOAT32LE: i32 = 5;
    const PA_STREAM_PLAYBACK: i32 = 1;

    #[repr(C)]
    struct PaSampleSpec {
        format: i32,
        rate: u32,
        channels: u8,
    }

    #[repr(C)]
    struct PaBufferAttr {
        maxlength: u32,
        tlength: u32,
        prebuf: u32,
        minreq: u32,
        fragsize: u32,
    }

    type PaSimple = *mut c_void;
    audio_api!(PulseApi, c"libpulse-simple.so.0", {
        pa_simple_new: unsafe extern "C" fn(
            *const c_char, *const c_char, i32, *const c_char, *const c_char,
            *const PaSampleSpec, *const c_void, *const PaBufferAttr, *mut i32,
        ) -> PaSimple,
        pa_simple_write: unsafe extern "C" fn(PaSimple, *const c_void, usize, *mut i32) -> i32,
        pa_simple_drain: unsafe extern "C" fn(PaSimple, *mut i32) -> i32,
        pa_simple_flush: unsafe extern "C" fn(PaSimple, *mut i32) -> i32,
        pa_simple_free: unsafe extern "C" fn(PaSimple),
    });

    struct Pulse {
        api: PulseApi,
        stream: PaSimple,
        drained: bool,
    }

    impl Pulse {
        fn open() -> Result<Self, String> {
            let api = PulseApi::load()?;
            let spec = PaSampleSpec {
                format: PA_SAMPLE_FLOAT32LE,
                rate: synth::RATE,
                channels: CHANNELS as u8,
            };
            let attr = PaBufferAttr {
                maxlength: u32::MAX,
                tlength: (3 * FRAMES * CHANNELS * size_of::<f32>()) as u32, // 30 ms in bytes
                prebuf: u32::MAX,
                minreq: u32::MAX,
                fragsize: u32::MAX,
            };
            let mut error = 0;
            // SAFETY: the C strings, spec, attributes and error slot live
            // through the call. Null selects the default server, sink and map.
            let stream = unsafe {
                (api.pa_simple_new)(
                    ptr::null(),
                    c"Marquee Launcher".as_ptr(),
                    PA_STREAM_PLAYBACK,
                    ptr::null(),
                    c"Interface sounds".as_ptr(),
                    &spec,
                    ptr::null(),
                    &attr,
                    &mut error,
                )
            };
            if stream.is_null() {
                return Err(format!("pa_simple_new failed ({error})"));
            }
            Ok(Self {
                api,
                stream,
                drained: false,
            })
        }
    }

    impl Sink for Pulse {
        fn write(&mut self, pcm: &[f32]) -> Result<(), String> {
            self.drained = false;
            let mut error = 0;
            // SAFETY: the stream is live and exclusively owned. The slice
            // contains exactly this many readable bytes until write returns.
            let result = unsafe {
                (self.api.pa_simple_write)(
                    self.stream,
                    pcm.as_ptr().cast(),
                    size_of_val(pcm),
                    &mut error,
                )
            };
            if result < 0 {
                return Err(format!("pa_simple_write failed ({error})"));
            }
            Ok(())
        }

        fn drain(&mut self) -> Result<(), String> {
            let mut error = 0;
            // SAFETY: this is a live playback stream with a writable error slot.
            if unsafe { (self.api.pa_simple_drain)(self.stream, &mut error) } < 0 {
                return Err(format!("pa_simple_drain failed ({error})"));
            }
            self.drained = true;
            Ok(())
        }
    }

    impl Drop for Pulse {
        fn drop(&mut self) {
            // SAFETY: we uniquely own this stream. Discard any queued data on
            // error or hangup, then free it once before unloading the library.
            unsafe {
                if !self.drained {
                    (self.api.pa_simple_flush)(self.stream, ptr::null_mut());
                }
                (self.api.pa_simple_free)(self.stream);
            }
        }
    }

    // alsa/pcm.h uses unsigned long and long for frame counts.
    const SND_PCM_STREAM_PLAYBACK: i32 = 0;
    const SND_PCM_ACCESS_RW_INTERLEAVED: i32 = 3;
    const SND_PCM_FORMAT_FLOAT_LE: i32 = 14;
    const SND_PCM_FORMAT_S16_LE: i32 = 2;

    type Pcm = *mut c_void;
    audio_api!(AlsaApi, c"libasound.so.2", {
        snd_pcm_open: unsafe extern "C" fn(*mut Pcm, *const c_char, i32, i32) -> i32,
        snd_pcm_set_params: unsafe extern "C" fn(Pcm, i32, i32, u32, u32, i32, u32) -> i32,
        snd_pcm_writei: unsafe extern "C" fn(Pcm, *const c_void, c_ulong) -> c_long,
        snd_pcm_recover: unsafe extern "C" fn(Pcm, i32, i32) -> i32,
        snd_pcm_prepare: unsafe extern "C" fn(Pcm) -> i32,
        snd_pcm_drain: unsafe extern "C" fn(Pcm) -> i32,
        snd_pcm_drop: unsafe extern "C" fn(Pcm) -> i32,
        snd_pcm_close: unsafe extern "C" fn(Pcm) -> i32,
    });

    struct Alsa {
        api: AlsaApi,
        pcm: Pcm,
        s16: Option<Vec<i16>>,
        drained: bool,
    }

    impl Alsa {
        fn open() -> Result<Self, String> {
            let api = AlsaApi::load()?;
            let mut pcm = ptr::null_mut();
            // SAFETY: pcm is a writable out-pointer. The default device name
            // is NUL-terminated and mode 0 requests blocking playback.
            let result = unsafe {
                (api.snd_pcm_open)(&mut pcm, c"default".as_ptr(), SND_PCM_STREAM_PLAYBACK, 0)
            };
            if result < 0 {
                return Err(format!("snd_pcm_open failed ({result})"));
            }
            let mut sink = Self {
                api,
                pcm,
                s16: None,
                drained: false,
            };
            // SAFETY: a successful open gave us sole ownership of this handle.
            // Request interleaved stereo, software resampling and 40 ms latency.
            let configure = |format| unsafe {
                (sink.api.snd_pcm_set_params)(
                    pcm,
                    format,
                    SND_PCM_ACCESS_RW_INTERLEAVED,
                    CHANNELS as u32,
                    synth::RATE,
                    1,
                    40_000,
                )
            };
            if configure(SND_PCM_FORMAT_FLOAT_LE) < 0 {
                let result = configure(SND_PCM_FORMAT_S16_LE);
                if result < 0 {
                    return Err(format!("snd_pcm_set_params failed ({result})"));
                }
                sink.s16 = Some(Vec::with_capacity(FRAMES * CHANNELS));
            }
            Ok(sink)
        }
    }

    impl Sink for Alsa {
        fn write(&mut self, pcm: &[f32]) -> Result<(), String> {
            if self.drained {
                // A Play arrived during drain. ALSA left the PCM in SETUP.
                // SAFETY: the configured PCM is still owned by this sink.
                let result = unsafe { (self.api.snd_pcm_prepare)(self.pcm) };
                if result < 0 {
                    return Err(format!("snd_pcm_prepare failed ({result})"));
                }
                self.drained = false;
            }
            if let Some(buf) = &mut self.s16 {
                buf.clear();
                buf.extend(pcm.iter().map(|s| (s * 32768.0).round() as i16));
            }

            let mut offset = 0;
            let mut recovered = false;
            while offset < pcm.len() {
                let data = match &self.s16 {
                    Some(buf) => buf[offset..].as_ptr().cast(),
                    None => pcm[offset..].as_ptr().cast(),
                };
                let frames = (pcm.len() - offset) / CHANNELS;
                // SAFETY: the selected buffer matches the PCM format and has
                // this many complete stereo frames left for the blocking call.
                let written =
                    unsafe { (self.api.snd_pcm_writei)(self.pcm, data, frames as c_ulong) };
                if written < 0 && !recovered {
                    // Retry once per chunk after an underrun or interruption.
                    // SAFETY: this error came from the same live PCM handle.
                    let result = unsafe { (self.api.snd_pcm_recover)(self.pcm, written as i32, 1) };
                    if result < 0 {
                        return Err(format!("snd_pcm_recover failed ({result})"));
                    }
                    recovered = true;
                    continue;
                }
                if written <= 0 || written as usize > frames {
                    return Err(format!("snd_pcm_writei failed ({written})"));
                }
                offset += written as usize * CHANNELS;
            }
            Ok(())
        }

        fn drain(&mut self) -> Result<(), String> {
            // SAFETY: this sink owns a configured playback PCM.
            let result = unsafe { (self.api.snd_pcm_drain)(self.pcm) };
            if result < 0 {
                return Err(format!("snd_pcm_drain failed ({result})"));
            }
            self.drained = true;
            Ok(())
        }
    }

    impl Drop for Alsa {
        fn drop(&mut self) {
            // SAFETY: we own the open PCM. Stop any undrained playback and
            // close it once while the library is still loaded.
            unsafe {
                if !self.drained {
                    (self.api.snd_pcm_drop)(self.pcm);
                }
                (self.api.snd_pcm_close)(self.pcm);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::cell::Cell;
        use std::sync::mpsc::{channel, Sender};

        #[derive(Default)]
        struct Recording {
            pcm: Vec<f32>,
            drains: Vec<usize>,
            dropped: bool,
        }

        // Advance the clock by the audio written, with no sleeps or device.
        struct Fake<'a> {
            clock: &'a Cell<Instant>,
            recording: &'a mut Recording,
            tx: Option<Sender<Cmd>>,
            after_write: Option<Cmd>,
            during_drain: Option<Cmd>,
            fail_second_write: bool,
        }

        impl Fake<'_> {
            fn send(&self, cmd: Cmd) {
                self.tx.as_ref().unwrap().send(cmd).unwrap();
            }
        }

        impl Sink for Fake<'_> {
            fn write(&mut self, pcm: &[f32]) -> Result<(), String> {
                if self.fail_second_write && !self.recording.pcm.is_empty() {
                    return Err("device gone".into());
                }
                assert!(pcm.len() <= FRAMES * CHANNELS);
                let (frames, rest) = pcm.as_chunks::<CHANNELS>();
                assert!(rest.is_empty());
                assert!(frames.iter().all(|[left, right]| left == right));
                let duration = Duration::from_secs_f64(frames.len() as f64 / synth::RATE as f64);
                self.clock.set(self.clock.get() + duration);
                self.recording
                    .pcm
                    .extend(frames.iter().map(|[left, _]| left));
                assert!(self.recording.pcm.len() < 12 * synth::RATE as usize);
                if let Some(cmd) = self.after_write.take() {
                    self.send(cmd);
                }
                Ok(())
            }

            fn drain(&mut self) -> Result<(), String> {
                self.recording.drains.push(self.recording.pcm.len());
                if let Some(cmd) = self.during_drain.take() {
                    self.send(cmd);
                }
                Ok(())
            }
        }

        impl Drop for Fake<'_> {
            fn drop(&mut self) {
                self.recording.dropped = true;
            }
        }

        fn play(cue: Cue, setup: impl FnOnce(&mut Fake<'_>)) -> (Result<End, String>, Recording) {
            let (tx, rx) = channel();
            let clock = Cell::new(Instant::now());
            let mut recording = Recording::default();
            let mut sink = Fake {
                clock: &clock,
                recording: &mut recording,
                tx: Some(tx),
                after_write: None,
                during_drain: None,
                fail_second_write: false,
            };
            setup(&mut sink);
            let bank = render_bank();
            let mut mixer = Mixer::default();
            mixer.play(cue, bank[cue.index()].clone(), 1.0);
            let end = pump(Box::new(sink), &rx, &mut mixer, &bank, || clock.get());
            assert!(recording.dropped);
            if end == Ok(End::Closed) {
                assert!(mixer.is_idle());
                assert_eq!(recording.drains.last(), Some(&recording.pcm.len()));
            }
            (end, recording)
        }

        #[test]
        fn plays_stereo_then_closes_after_ten_seconds_of_silence() {
            let (end, audio) = play(Cue::Tick, |_| {});
            assert_eq!(end, Ok(End::Closed));
            let tick = synth::render(synth::recipe(Cue::Tick));
            assert!(audio.pcm.starts_with(&tick));
            assert!(tick.iter().any(|&s| s != 0.0));
            let silence = &audio.pcm[tick.len()..];
            assert_eq!(silence.len(), 10 * synth::RATE as usize);
            assert!(silence.iter().all(|&s| s == 0.0));
            assert_eq!(audio.drains.len(), 1);
        }

        #[test]
        fn immediate_close_fades_only_the_next_two_ms_then_drains() {
            let (end, audio) = play(Cue::Launch, |sink| {
                sink.after_write = Some(Cmd::Close(Duration::ZERO));
            });
            assert_eq!(end, Ok(End::Closed));
            assert_eq!(audio.drains, [FRAMES + CUT_FADE]);
            let launch = synth::render(synth::recipe(Cue::Launch));
            assert_eq!(&audio.pcm[..FRAMES], &launch[..FRAMES]);
            for i in 0..CUT_FADE {
                let gain = (CUT_FADE - i) as f32 / CUT_FADE as f32;
                assert_eq!(audio.pcm[FRAMES + i], launch[FRAMES + i] * gain);
            }
        }

        #[test]
        fn close_allows_a_short_cue_to_finish_and_drains_without_waiting() {
            let (end, audio) = play(Cue::Tick, |sink| {
                sink.send(Cmd::Close(Duration::from_millis(900)));
            });
            assert_eq!(end, Ok(End::Closed));
            assert_eq!(audio.pcm, synth::render(synth::recipe(Cue::Tick)));
            assert_eq!(audio.drains.len(), 1);
        }

        #[test]
        fn earliest_close_deadline_cuts_a_long_cue() {
            let (end, audio) = play(Cue::Chime, |sink| {
                sink.send(Cmd::Close(Duration::from_millis(30)));
                sink.after_write = Some(Cmd::Close(Duration::from_millis(900)));
            });
            assert_eq!(end, Ok(End::Closed));
            assert_eq!(audio.drains, [3 * FRAMES + CUT_FADE]);
        }

        #[test]
        fn play_cancels_a_pending_close() {
            let (end, audio) = play(Cue::Tick, |sink| {
                sink.send(Cmd::Close(Duration::from_millis(10)));
                sink.after_write = Some(Cmd::Play(Cue::TickAlt, 1.0));
            });
            assert_eq!(end, Ok(End::Closed));
            assert_eq!(audio.drains, [3 * FRAMES + 10 * synth::RATE as usize]);
            assert!(audio.pcm[2 * FRAMES..3 * FRAMES].iter().any(|&s| s != 0.0));
        }

        #[test]
        fn play_during_drain_reuses_the_stream() {
            let (end, audio) = play(Cue::Tick, |sink| {
                sink.send(Cmd::Close(Duration::from_millis(900)));
                sink.during_drain = Some(Cmd::Play(Cue::TickAlt, 1.0));
            });
            assert_eq!(end, Ok(End::Closed));
            assert_eq!(
                audio.drains,
                [2 * FRAMES, 4 * FRAMES + 10 * synth::RATE as usize]
            );
            assert!(
                audio.pcm[2 * FRAMES..].starts_with(&synth::render(synth::recipe(Cue::TickAlt)))
            );
        }

        #[test]
        fn write_error_releases_the_sink_without_draining() {
            let (end, audio) = play(Cue::Tick, |sink| sink.fail_second_write = true);
            assert_eq!(end, Err("device gone".into()));
            assert_eq!(audio.pcm.len(), FRAMES);
            assert!(audio.drains.is_empty());
        }

        #[test]
        fn hangup_releases_the_sink_without_writing_or_draining() {
            let (end, audio) = play(Cue::Tick, |sink| sink.tx = None);
            assert_eq!(end, Ok(End::Hangup));
            assert!(audio.pcm.is_empty());
            assert!(audio.drains.is_empty());
        }

        #[test]
        #[ignore = "opens the default audio output and writes silence"]
        fn native_sink_can_resume_after_drain() {
            let mut sink = open().unwrap();
            for _ in 0..2 {
                sink.write(&[0.0; FRAMES * CHANNELS]).unwrap();
                sink.drain().unwrap();
            }
        }
    }
}
