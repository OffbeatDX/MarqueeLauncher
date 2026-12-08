//! The sound thread: owns the cue bank, the mixer and, only while something is
//! playing, a WASAPI shared-mode stream on the default output device.
//!
//! Why WASAPI here: `PlaySoundW` plays one sound at a time (a tick would cut
//! off the launch sound), and the pure-Rust audio crates bring a dependency
//! tree for what is one small render loop. The `windows` crate is already in
//! the build (marquee-asio-admin uses it for endpoint enumeration), so this
//! costs a few COM interface stubs, not a new dependency.
//!
//! The stream is opened by the first sound and closed again after
//! [`IDLE_CLOSE`] of silence, or at once when asked to ([`Output::close`],
//! at a game launch or when sounds are turned off). A device that can't be
//! opened (none, unplugged, held exclusively) or that goes away mid-sound
//! is given up silently: the attempt is retried at the next sound, at most
//! once every [`RETRY_AFTER`], and never in a loop.

use super::Cue;
use std::sync::mpsc::Sender;
use std::time::Duration;

/// Close the stream after this long with nothing playing. Long enough that
/// browsing doesn't reopen it at every pause, short enough that it isn't
/// holding the device (or keeping Windows from sleeping) for long.
#[cfg_attr(not(windows), allow(dead_code))]
const IDLE_CLOSE: Duration = Duration::from_secs(10);

/// After a failed open (or a lost device), don't try again for this long.
#[cfg_attr(not(windows), allow(dead_code))]
const RETRY_AFTER: Duration = Duration::from_secs(5);

#[cfg_attr(not(windows), allow(dead_code))]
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
    /// if the thread can't be started, or off Windows.
    pub(crate) fn spawn() -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        if !cfg!(windows) {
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

#[cfg(not(windows))]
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
