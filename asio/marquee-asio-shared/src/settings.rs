//! `AsioSettings` — the durable, cross-app ASIO settings.
//!
//! # Why this is separate from [`AsioConfig`](crate::AsioConfig)
//!
//! `asio.json` is a *handoff*: rewritten immediately before a launch, read once
//! by the driver at `init()`, and carrying per-game overrides that only make
//! sense for the process about to start. It is a snapshot, not a setting.
//!
//! `asio-settings.json` is what the *user* chose. More than one app fronts the
//! same driver — the launcher and the standalone tray app — and both must show
//! and edit the same values, so it cannot live in either one's private config.
//! It sits beside the other handoff files under `%APPDATA%\MarqueeASIO`,
//! for the same reason they do: it has to be findable from the environment
//! alone (see [`paths`](crate::paths)).
//!
//! # Keeping two apps in sync
//!
//! [`SharedSettings`] owns both directions:
//!
//! * **Writing** is coalesced on a background thread. Dragging a fader emits a
//!   change per mouse-move; without a debounce that is a file write per frame.
//! * **Reading** is an mtime poll ([`SharedSettings::poll`]) that reports only
//!   *peer* changes. Two guards keep a process from reacting to its own write:
//!   a pending write means the file on disk is older than what we believe, and
//!   a `revision` matching our last write means we are seeing our own echo.
//!   Without them, a poll landing mid-drag would snap the fader back.
//!
//! Live volume changes do **not** travel this way — they go through the
//! shared-memory block in [`volume`](crate::volume), which reaches a driver
//! already running inside a game. This file is what makes them survive a
//! restart, and what the *next* launch is built from.
//!
//! # Bounded saves
//!
//! A save waits on two things it doesn't control: a save already running in
//! this process, and the peer app's cross-process file lock. Neither wait may
//! be unbounded — the launcher flushes on the UI thread right before a launch,
//! and a peer stuck mid-save must not freeze it. Each save attempt therefore
//! gives up after [`SAVE_TIMEOUT`]. A save that fails or times out keeps the
//! edit queued (folding in anything edited meanwhile), records the error for
//! [`SharedSettings::take_error`], and the background writer retries it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use crate::atomic::atomic_write_json;
use crate::volume::{percent_to_gain, VolumeShare, MAX_PERCENT};
use crate::AsioConfig;

/// Buffer sizes offered in the UI, in frames. `0` means "let the downstream
/// driver pick", which is the right answer unless the user is chasing latency.
pub const BUFFER_CHOICES: &[u32] = &[0, 16, 32, 64, 128, 256, 512, 1024, 2048];

/// How long to coalesce writes. Long enough that a fader drag is one write,
/// short enough that the peer app sees the change on its next poll.
const DEBOUNCE: Duration = Duration::from_millis(250);

/// Longest one save attempt may wait, in total, for a save already in flight
/// in this process and for the peer app's file lock. A healthy save holds the
/// lock for one small read + fsync'd write, so this only trips when the peer
/// is wedged — and then the caller (a launch) should go on without it.
const SAVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Pause before the background writer retries a failed save.
const RETRY_BACKOFF: Duration = Duration::from_secs(1);

/// How often a contended lock is re-tried while waiting for it.
const LOCK_POLL: Duration = Duration::from_millis(10);

/// The user's ASIO settings, shared by every app that fronts the driver.
///
/// Every field is `#[serde(default)]` so a file written by a newer or older
/// peer degrades to defaults rather than failing to parse — the same tolerance
/// discipline as [`AsioConfig`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AsioSettings {
    /// Downstream hardware ASIO driver to host (e.g. "Focusrite USB ASIO").
    pub output_asio_driver: String,
    /// Requested buffer size in frames; `0` = let the driver pick.
    pub buffer_frames: u32,
    /// Enable the OBS-capture mirror stream.
    pub mirror_enabled: bool,
    /// WASAPI endpoint id the mirror renders to.
    pub mirror_device_id: String,
    /// Level applied to the audio the player hears, as a percentage.
    pub output_volume: u32,
    /// Level applied to the OBS mirror feed, independent of `output_volume`.
    pub loopback_volume: u32,
    /// Driver log verbosity: `"off"`, `"error"`, `"info"`, or `"debug"`.
    pub log_level: String,
    /// Bumped on every write. Lets a process recognise the echo of its own
    /// write when it polls, and makes "who wrote last" answerable by eye.
    pub revision: u64,
}

impl Default for AsioSettings {
    fn default() -> Self {
        Self {
            output_asio_driver: String::new(),
            buffer_frames: 0,
            mirror_enabled: false,
            mirror_device_id: String::new(),
            output_volume: 100,
            loopback_volume: 100,
            log_level: "info".to_string(),
            revision: 0,
        }
    }
}

impl AsioSettings {
    /// Clamp everything into range. Called before every write, so a hand-edited
    /// file or an older peer's values can't put the UI into a state it can't
    /// represent.
    pub fn normalize(&mut self) {
        self.output_volume = self.output_volume.min(MAX_PERCENT);
        self.loopback_volume = self.loopback_volume.min(MAX_PERCENT);
        if !BUFFER_CHOICES.contains(&self.buffer_frames) {
            self.buffer_frames = 0;
        }
        if self.log_level.is_empty() {
            self.log_level = "info".into();
        }
        // A mirror device is what makes the mirror meaningful; without one the
        // flag would enable a stream with nowhere to go.
        if self.mirror_device_id.is_empty() {
            self.mirror_enabled = false;
        }
    }

    /// Build the driver handoff. `game` is `(id, name)` for the driver log —
    /// `None` when nothing launched this (the tray app writing the current
    /// settings so a hand-started game picks them up).
    pub fn to_config(&self, game: Option<(&str, &str)>) -> AsioConfig {
        let (game_id, game_name) = game.unwrap_or(("", ""));
        AsioConfig {
            output_asio_driver: self.output_asio_driver.clone(),
            buffer_frames: self.buffer_frames,
            mirror_enabled: self.mirror_enabled && !self.mirror_device_id.is_empty(),
            mirror_device_id: self.mirror_device_id.clone(),
            // Starting levels only — once running, the driver follows the live
            // shared block so the faders work mid-game.
            output_volume: self.output_volume,
            loopback_volume: self.loopback_volume,
            log_level: self.log_level.clone(),
            game_id: game_id.to_string(),
            game_name: game_name.to_string(),
            ..Default::default()
        }
    }

    /// Read from an explicit path. `None` if absent or unparseable — callers
    /// fall back to [`Default`] rather than treating it as an error, since a
    /// first run legitimately has no file.
    pub fn read(path: &Path) -> Option<AsioSettings> {
        let json = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&json).ok()
    }
}

/// The committed revision is assigned while holding the cross-process file lock,
/// based on the latest disk revision. The clock alone does not ensure uniqueness.
fn next_revision(prev: u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    now.max(prev + 1)
}

fn mtime_of(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// A queued edit keeps the values it started from, so a write can apply just
/// the fields this process changed and keep a peer's changes to the others.
struct Pending {
    base: AsioSettings,
    value: AsioSettings,
}

struct State {
    /// What this process believes the settings are.
    current: AsioSettings,
    /// Edit not yet written. `Some` means the file is behind `current`.
    pending: Option<Pending>,
    /// A write is on its way to disk; the file may change under us.
    in_flight: bool,
    /// mtime of the file contents this process last consumed or produced.
    seen: Option<SystemTime>,
    /// Revision of this process's last successful write.
    last_written: u64,
    /// Last write failure, for [`SharedSettings::take_error`].
    error: Option<String>,
    shutdown_deadline: Option<Instant>,
    /// A write merged in a peer's change the UI hasn't shown yet.
    merged_for_ui: bool,
}

struct Inner {
    path: PathBuf,
    /// Never held across file I/O: UI threads take it on every fader move.
    state: Mutex<State>,
    cv: Condvar,
    /// Serializes writes, so `flush` waits for one already in flight.
    io: Mutex<()>,
    /// Bound on one save attempt ([`SAVE_TIMEOUT`]; shorter in tests).
    timeout: Duration,
}

/// Handle to the shared settings: a cached current value, a coalescing writer
/// that merges with concurrent writers, and a poll that surfaces changes made
/// by another app.
pub struct SharedSettings {
    inner: Arc<Inner>,
    writer: Option<std::thread::JoinHandle<()>>,
}

/// `onto` with every field that differs between `base` and `value` taken from
/// `value`. The revision is left to the caller.
fn overlay(base: &AsioSettings, value: &AsioSettings, mut onto: AsioSettings) -> AsioSettings {
    macro_rules! field {
        ($f:ident) => {
            if base.$f != value.$f {
                onto.$f = value.$f.clone();
            }
        };
    }
    field!(output_asio_driver);
    field!(buffer_frames);
    field!(mirror_enabled);
    field!(mirror_device_id);
    field!(output_volume);
    field!(loopback_volume);
    field!(log_level);
    onto.normalize();
    onto
}

fn merge(base: &AsioSettings, value: &AsioSettings, disk: AsioSettings) -> AsioSettings {
    let mut merged = overlay(base, value, disk);
    merged.revision = next_revision(merged.revision.max(value.revision));
    merged
}

/// Sleep one poll interval before re-trying a contended lock, or fail with
/// `TimedOut` once `deadline` has passed. Never sleeps past the deadline.
fn wait_for_retry(deadline: Instant, what: &str) -> std::io::Result<()> {
    let now = Instant::now();
    if now >= deadline {
        return Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("timed out waiting for {what}"),
        ));
    }
    std::thread::sleep(LOCK_POLL.min(deadline - now));
    Ok(())
}

// Lock a sibling file, not the replaced JSON inode. Closing the handle releases
// the OS lock on crash. Both UI processes serialize read/merge/replace together.
struct FileLock {
    _file: std::fs::File,
    #[cfg(not(windows))]
    path: PathBuf,
}

#[cfg(not(windows))]
static HELD_LOCKS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(not(windows))]
impl Drop for FileLock {
    fn drop(&mut self) {
        HELD_LOCKS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|p| p != &self.path);
    }
}

/// Take the cross-process settings lock, giving up with `TimedOut` at
/// `deadline`. Always makes at least one attempt, so an already-passed
/// deadline still succeeds on an uncontended lock.
fn lock_file(path: &Path, deadline: Instant) -> std::io::Result<FileLock> {
    const WHAT: &str = "another app to finish saving ASIO settings";
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path.with_extension("lock"))?;
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::{
            Foundation::ERROR_LOCK_VIOLATION,
            Storage::FileSystem::{LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY},
            System::IO::OVERLAPPED,
        };
        loop {
            // SAFETY: OVERLAPPED is plain integers and pointers; all-zero is
            // its documented initial state.
            let mut ov: OVERLAPPED = unsafe { std::mem::zeroed() };
            // SAFETY: `file` is open for the whole call, and `ov` outlives it:
            // the handle isn't opened for overlapped I/O, so LockFileEx
            // completes synchronously and never touches `ov` after it returns.
            // FAIL_IMMEDIATELY makes a contended lock return at once instead of
            // blocking forever on a peer that never lets go.
            let locked = unsafe {
                LockFileEx(
                    file.as_raw_handle(),
                    LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                    0,
                    1,
                    0,
                    &mut ov,
                )
            } != 0;
            if locked {
                return Ok(FileLock { _file: file });
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_LOCK_VIOLATION as i32) {
                return Err(err);
            }
            wait_for_retry(deadline, WHAT)?;
        }
    }
    #[cfg(not(windows))]
    {
        let path = path.with_extension("lock");
        loop {
            let mut held = HELD_LOCKS.lock().unwrap_or_else(|e| e.into_inner());
            if !held.contains(&path) {
                held.push(path.clone());
                return Ok(FileLock { _file: file, path });
            }
            drop(held);
            wait_for_retry(deadline, WHAT)?;
        }
    }
}

impl Inner {
    /// Lock the state, recovering it if a panic poisoned the mutex. A UI
    /// callback that panicked mid-edit must not take every later fader move,
    /// the writer thread and `Drop` down with it.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a failed save for [`SharedSettings::take_error`] and return the
    /// same message for the caller.
    fn record_error(&self, s: &mut State, e: &std::io::Error) -> String {
        let msg = format!("Couldn't save ASIO settings: {e}");
        s.error = Some(msg.clone());
        msg
    }

    /// Write the queued edit, if any, giving up at `deadline`. On failure the
    /// edit stays queued for a retry and the error is both recorded for
    /// [`SharedSettings::take_error`] and returned.
    fn write_pending(&self, deadline: Instant) -> Result<(), String> {
        // Inert: nothing on disk to write to. Keep the in-memory value only.
        if self.path.as_os_str().is_empty() {
            self.state().pending = None;
            return Ok(());
        }
        // Wait for a save already running here, but not past the deadline: it
        // may itself be waiting on the peer's file lock. Our edit stays queued
        // either way, so whoever finishes (or the writer's retry) carries it.
        let _io = loop {
            match self.io.try_lock() {
                Ok(guard) => break guard,
                Err(TryLockError::Poisoned(p)) => break p.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    if let Err(e) = wait_for_retry(deadline, "an ASIO settings save in progress") {
                        // Nothing pending means the in-flight save holds every
                        // edit we know of; only report if ours is still waiting.
                        let mut s = self.state();
                        if s.pending.is_none() && !s.in_flight {
                            return Ok(());
                        }
                        return Err(self.record_error(&mut s, &e));
                    }
                }
            }
        };
        let edit = {
            let mut s = self.state();
            let Some(edit) = s.pending.take() else {
                return Ok(());
            };
            s.in_flight = true;
            edit
        };
        // Lock, read, merge and replace without holding `state`: the file lock
        // can wait on the other app, and the write ends in an fsync.
        let result = (|| -> std::io::Result<(AsioSettings, Option<SystemTime>)> {
            let _lock = lock_file(&self.path, deadline)?;
            let disk = match std::fs::read_to_string(&self.path) {
                // Treat corrupt on-disk settings like `read()` does (defaults)
                // so subsequent edits overwrite and heal the file instead of retrying forever.
                Ok(json) => serde_json::from_str::<AsioSettings>(&json).unwrap_or_default(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => AsioSettings::default(),
                Err(e) => return Err(e),
            };
            let merged = merge(&edit.base, &edit.value, disk);
            atomic_write_json(&self.path, &merged)?;
            Ok((merged, mtime_of(&self.path)))
        })();

        let mut s = self.state();
        s.in_flight = false;
        match result {
            Ok((merged, seen)) => {
                s.last_written = merged.revision;
                s.seen = seen;
                match s.pending.as_mut() {
                    None => {
                        let mut compared = merged.clone();
                        compared.revision = edit.value.revision;
                        s.merged_for_ui = compared != edit.value;
                        s.current = merged;
                    }
                    // Edited again while the write was out: keep those newer
                    // edits on top of what landed, and rebase them onto it.
                    Some(newer) => {
                        let mut rebased = overlay(&newer.base, &newer.value, merged.clone());
                        rebased.revision = newer.value.revision.max(merged.revision);
                        newer.base = merged;
                        newer.value = rebased.clone();
                        s.current = rebased;
                    }
                }
                Ok(())
            }
            Err(e) => {
                let msg = self.record_error(&mut s, &e);
                // Requeue, folding in anything edited meanwhile: `newer.base`
                // is `edit.value`, so edit.base -> newer.value covers both.
                s.pending = Some(match s.pending.take() {
                    None => edit,
                    Some(newer) => Pending {
                        base: edit.base,
                        value: newer.value,
                    },
                });
                // The writer may be idle (it only wakes on a new edit); make
                // sure it picks the requeued edit up for a retry.
                self.cv.notify_one();
                Err(msg)
            }
        }
    }
}

impl SharedSettings {
    /// Load from the well-known location. Missing or corrupt file yields
    /// defaults, which is the correct first-run behaviour.
    pub fn load() -> Self {
        Self::load_from(crate::settings_path())
    }

    /// In-memory placeholder for platforms without ASIO support: never reads or
    /// writes `asio-settings.json` on disk.
    pub fn inert() -> Self {
        let mut current = AsioSettings::default();
        current.normalize();
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(State {
                    current,
                    pending: None,
                    in_flight: false,
                    seen: None,
                    last_written: 0,
                    error: None,
                    shutdown_deadline: Some(Instant::now()),
                    merged_for_ui: false,
                }),
                path: PathBuf::new(),
                cv: Condvar::new(),
                io: Mutex::new(()),
                timeout: SAVE_TIMEOUT,
            }),
            writer: None,
        }
    }

    /// Load from an explicit path (tests, and anything relocating the file).
    pub fn load_from(path: PathBuf) -> Self {
        Self::load_with_timeout(path, SAVE_TIMEOUT)
    }

    fn load_with_timeout(path: PathBuf, timeout: Duration) -> Self {
        let mut current = AsioSettings::read(&path).unwrap_or_default();
        current.normalize();
        let inner = Arc::new(Inner {
            state: Mutex::new(State {
                current,
                pending: None,
                in_flight: false,
                seen: mtime_of(&path),
                last_written: 0,
                error: None,
                shutdown_deadline: None,
                merged_for_ui: false,
            }),
            path,
            cv: Condvar::new(),
            io: Mutex::new(()),
            timeout,
        });
        let w = inner.clone();
        let writer = std::thread::Builder::new()
            .name("asio-settings".into())
            .spawn(move || writer_loop(&w))
            .ok();
        Self { inner, writer }
    }

    /// Current settings as this process understands them.
    pub fn get(&self) -> AsioSettings {
        self.inner.state().current.clone()
    }

    /// Apply a change and queue it for writing. Returns the new value so
    /// callers can push it straight into their UI without re-reading.
    pub fn set(&self, f: impl FnOnce(&mut AsioSettings)) -> AsioSettings {
        let mut s = self.inner.state();
        // Coalesced edits keep the base of the first one, so the eventual
        // write still knows every field this burst touched.
        let base = s
            .pending
            .take()
            .map_or_else(|| s.current.clone(), |p| p.base);
        f(&mut s.current);
        s.current.normalize();
        s.current.revision = next_revision(s.current.revision);
        let value = s.current.clone();
        s.pending = Some(Pending {
            base,
            value: value.clone(),
        });
        self.inner.cv.notify_one();
        value
    }

    /// Adopt settings written elsewhere (the launcher's one-time migration out
    /// of its own config). Queues a write like [`Self::set`].
    pub fn replace(&self, next: AsioSettings) -> AsioSettings {
        self.set(|s| {
            let revision = s.revision;
            *s = next;
            s.revision = revision;
        })
    }

    /// Report a change made by *another* app (or merged in by our own write),
    /// or `None` if nothing changed. Cheap enough for a UI timer: a `stat` in
    /// the common case.
    pub fn poll(&self) -> Option<AsioSettings> {
        if self.inner.path.as_os_str().is_empty() {
            return None;
        }
        let mut s = self.inner.state();
        // Our own write is queued or landing, so the file is behind us or about
        // to change; reading it now could undo what the user is doing.
        if s.pending.is_some() || s.in_flight {
            return None;
        }
        let mtime = mtime_of(&self.inner.path);
        if mtime.is_none() || mtime == s.seen {
            if s.merged_for_ui {
                s.merged_for_ui = false;
                return Some(s.current.clone());
            }
            return None;
        }
        let mut next = AsioSettings::read(&self.inner.path)?;
        // Consumed either way, so the next tick doesn't re-read it.
        s.seen = mtime;
        if next.revision == s.last_written {
            return None; // the echo of our own write
        }
        next.normalize();
        s.current = next.clone();
        s.merged_for_ui = false;
        Some(next)
    }

    /// Re-read the file unconditionally, dropping any queued write. For an
    /// explicit user-driven "reload from disk"; peer changes arrive through
    /// [`Self::poll`] without needing this.
    pub fn reload(&self) -> AsioSettings {
        let mut s = self.inner.state();
        s.pending = None;
        s.current = AsioSettings::read(&self.inner.path).unwrap_or_default();
        s.current.normalize();
        s.seen = mtime_of(&self.inner.path);
        s.current.clone()
    }

    /// Take the last write failure, if any. Writes happen on a background
    /// thread and so can't report through [`Self::set`]; poll this alongside
    /// [`Self::poll`] to surface a full disk or a read-only profile.
    pub fn take_error(&self) -> Option<String> {
        self.inner.state().error.take()
    }

    /// Write any queued change now instead of waiting out the debounce, and
    /// wait for a write already in flight. Called before a launch hands the
    /// settings to the driver, and on exit.
    ///
    /// Bounded like every save (see the module docs); a failure is not lost —
    /// the edit stays queued for the writer to retry and the error surfaces
    /// through [`Self::take_error`]. Use [`Self::flush_checked`] to act on it.
    pub fn flush(&self) {
        let _ = self.flush_checked();
    }

    /// [`Self::flush`], reporting whether the file now holds everything this
    /// process has set. `Err` carries the same message [`Self::take_error`]
    /// will return; the edit stays queued and the background writer retries
    /// it, so a launch can proceed with [`Self::get`] and the file catches up.
    pub fn flush_checked(&self) -> Result<(), String> {
        self.inner
            .write_pending(Instant::now() + self.inner.timeout)
    }

    // ---- Live volume: shared by every app that fronts the driver ----

    /// Join the live volume block, creating it if no other app has yet, and
    /// return it to hold for the process lifetime (the block lives as long as
    /// any holder does, which is what lets a game pick up levels set before
    /// it launched).
    ///
    /// Only the app that *created* the block seeds it with the saved levels.
    /// If another app is already running it owns the live levels, and seeding
    /// over them would move a fader the user can hear.
    pub fn open_volume(&self) -> Option<VolumeShare> {
        self.join_volume(VolumeShare::create_or_open())
    }

    fn join_volume(&self, opened: Option<(VolumeShare, bool)>) -> Option<VolumeShare> {
        opened.map(|(v, created)| {
            if created {
                self.publish_volume(&v);
            }
            v
        })
    }

    /// Push the saved levels into the live block. For when the *other* app
    /// changed them: the file is already right, but a running driver only
    /// ever reads the block.
    pub fn publish_volume(&self, volume: &VolumeShare) {
        let a = self.get();
        volume.set_output_gain(percent_to_gain(a.output_volume));
        volume.set_loopback_gain(percent_to_gain(a.loopback_volume));
    }

    /// Set the output (`output == true`) or loopback level: audible at once
    /// through the live block, durable through the debounced settings write
    /// (whose failures surface later through [`Self::take_error`]). Returns
    /// the clamped percentage for the caller to show.
    pub fn set_volume(&self, volume: Option<&VolumeShare>, output: bool, percent: i32) -> u32 {
        let percent = percent.clamp(0, MAX_PERCENT as i32) as u32;
        if let Some(v) = volume {
            let gain = percent_to_gain(percent);
            if output {
                v.set_output_gain(gain);
            } else {
                v.set_loopback_gain(gain);
            }
        }
        self.set(|a| {
            if output {
                a.output_volume = percent;
            } else {
                a.loopback_volume = percent;
            }
        });
        percent
    }
}

impl Drop for SharedSettings {
    fn drop(&mut self) {
        self.inner.state().shutdown_deadline = Some(Instant::now() + self.inner.timeout);
        self.inner.cv.notify_all();
        // The writer flushes a queued change before it exits, so a value set
        // moments before shutdown still reaches disk. That last save is
        // bounded too: a peer holding the lock costs at most one timeout here,
        // and then the edit is dropped rather than hanging shutdown.
        if let Some(w) = self.writer.take() {
            let _ = w.join();
        } else {
            self.flush();
        }
    }
}

fn writer_loop(inner: &Inner) {
    loop {
        {
            let mut s = inner.state();
            while s.pending.is_none() && s.shutdown_deadline.is_none() {
                s = inner.cv.wait(s).unwrap_or_else(|e| e.into_inner());
            }
            // Coalesce a burst into one write, waking immediately on stop/Drop.
            let (s, _) = inner
                .cv
                .wait_timeout_while(s, DEBOUNCE, |s| s.shutdown_deadline.is_none())
                .unwrap_or_else(|e| e.into_inner());
            let shutdown = s.shutdown_deadline;
            drop(s);
            if let Some(deadline) = shutdown {
                let _ = inner.write_pending(deadline);
                return;
            }
        }
        if inner.write_pending(Instant::now() + inner.timeout).is_err() {
            // Back off after an I/O error or lock timeout rather than spin on
            // the retry, waking immediately on stop. The edit stays queued, so
            // the next loop retries it.
            let s = inner.state();
            let _ = inner
                .cv
                .wait_timeout_while(s, RETRY_BACKOFF, |s| s.shutdown_deadline.is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_peers_preserve_unrelated_edits() {
        let path = temp_path("merge");
        let a = SharedSettings::load_from(path.clone());
        let b = SharedSettings::load_from(path.clone());
        a.set(|s| s.output_volume = 37);
        a.flush();
        b.set(|s| s.buffer_frames = 256);
        b.flush();
        let disk = AsioSettings::read(&path).unwrap();
        assert_eq!(disk.output_volume, 37);
        assert_eq!(disk.buffer_frames, 256);
        assert!(disk.revision > a.get().revision);
        drop(a);
        drop(b);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn concurrent_writers_merge_and_leave_valid_json() {
        let path = temp_path("concurrent");
        let a = SharedSettings::load_from(path.clone());
        let b = SharedSettings::load_from(path.clone());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for v in 20..40 {
                    a.set(|s| s.output_volume = v);
                    a.flush();
                }
            });
            scope.spawn(|| {
                for _ in 0..20 {
                    b.set(|s| s.buffer_frames = 128);
                    b.flush();
                    b.set(|s| s.buffer_frames = 512);
                    b.flush();
                }
            });
        });
        assert!(a.take_error().is_none());
        assert!(b.take_error().is_none());
        let disk = AsioSettings::read(&path).unwrap();
        assert_eq!(disk.output_volume, 39);
        assert_eq!(disk.buffer_frames, 512);
        drop(a);
        drop(b);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn set_does_not_wait_for_a_blocked_write() {
        let path = temp_path("blocked");
        let a = SharedSettings::load_from(path.clone());
        // Stand in for the other app mid-write: the writer thread will block
        // on this lock with the first edit in flight.
        let held = lock_file(&path, Instant::now()).unwrap();
        a.set(|s| s.output_volume = 40);
        std::thread::sleep(DEBOUNCE + std::time::Duration::from_millis(150));
        let started = std::time::Instant::now();
        a.set(|s| s.buffer_frames = 256);
        assert!(
            started.elapsed() < std::time::Duration::from_millis(50),
            "set() waited on file I/O"
        );
        assert_eq!(a.poll(), None, "poll must not read the file mid-write");
        drop(held);
        a.flush_checked().expect("flush after the lock is released");
        let disk = AsioSettings::read(&path).unwrap();
        assert_eq!((disk.output_volume, disk.buffer_frames), (40, 256));
        let now = a.get();
        assert_eq!((now.output_volume, now.buffer_frames), (40, 256));
        drop(a);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("lock"));
    }

    fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(path.with_extension("lock"));
    }

    /// Poll `f` until it holds or `limit` passes.
    fn eventually(limit: Duration, mut f: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + limit;
        while Instant::now() < end {
            if f() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        f()
    }

    #[test]
    fn lock_file_times_out_instead_of_blocking() {
        let path = temp_path("lock-timeout");
        let held = lock_file(&path, Instant::now()).unwrap();
        let started = Instant::now();
        let err = lock_file(&path, Instant::now() + Duration::from_millis(100))
            .err()
            .expect("a held lock must not be granted twice");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        let waited = started.elapsed();
        assert!(
            waited >= Duration::from_millis(90),
            "gave up early: {waited:?}"
        );
        assert!(
            waited < Duration::from_secs(1),
            "waited too long: {waited:?}"
        );
        drop(held);
        // Released: even a passed deadline gets the one attempt it needs.
        assert!(lock_file(&path, Instant::now()).is_ok());
        cleanup(&path);
    }

    #[test]
    fn flush_checked_is_bounded_and_keeps_the_edit_queued() {
        let path = temp_path("flush-timeout");
        let a = SharedSettings::load_with_timeout(path.clone(), Duration::from_millis(100));
        let held = lock_file(&path, Instant::now()).unwrap();
        a.set(|s| s.output_volume = 44);

        let started = Instant::now();
        let err = a.flush_checked().expect_err("peer holds the lock");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "flush_checked blocked for {:?}",
            started.elapsed()
        );
        assert!(err.contains("timed out"), "{err}");
        // The error is also there for the UI's take_error poll.
        assert!(a.take_error().is_some_and(|e| e.contains("timed out")));
        // The edit is kept, and still shields it from a stale file.
        assert_eq!(a.get().output_volume, 44);
        assert_eq!(a.poll(), None);
        assert!(AsioSettings::read(&path).is_none(), "nothing reached disk");

        // Edits made while the save is stuck fold into the retry.
        a.set(|s| s.buffer_frames = 256);
        // Plain flush() stays compatible: bounded, no result.
        let started = Instant::now();
        a.flush();
        assert!(started.elapsed() < Duration::from_secs(1));

        drop(held);
        // The writer thread may be mid-attempt, so allow a few bounded tries.
        assert!(
            eventually(Duration::from_secs(3), || a.flush_checked().is_ok()),
            "flush never succeeded after the lock was released"
        );
        let disk = AsioSettings::read(&path).unwrap();
        assert_eq!((disk.output_volume, disk.buffer_frames), (44, 256));
        drop(a);
        cleanup(&path);
    }

    #[test]
    fn writer_retries_a_failed_save_once_the_lock_frees() {
        let path = temp_path("writer-retry");
        let a = SharedSettings::load_with_timeout(path.clone(), Duration::from_millis(100));
        let held = lock_file(&path, Instant::now()).unwrap();
        a.set(|s| s.loopback_volume = 61);

        // The background save times out and reports it...
        assert!(
            eventually(Duration::from_secs(3), || a.take_error().is_some()),
            "background save never reported the lock timeout"
        );
        assert_eq!(a.get().loopback_volume, 61);

        // ...then, with no further edits or flushes, retries on its own.
        drop(held);
        assert!(
            eventually(Duration::from_secs(5), || {
                AsioSettings::read(&path).is_some_and(|d| d.loopback_volume == 61)
            }),
            "writer never retried the queued edit"
        );
        drop(a);
        cleanup(&path);
    }

    #[test]
    fn drop_is_bounded_while_a_peer_holds_the_lock() {
        let path = temp_path("drop-bounded");
        let held = lock_file(&path, Instant::now()).unwrap();
        let started = Instant::now();
        {
            let a = SharedSettings::load_with_timeout(path.clone(), Duration::from_millis(100));
            a.set(|s| s.output_volume = 12);
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "drop hung on the peer's lock for {:?}",
            started.elapsed()
        );
        drop(held);
        cleanup(&path);
    }

    #[test]
    fn flush_checked_with_nothing_queued_is_ok() {
        let path = temp_path("flush-idle");
        let a = SharedSettings::load_from(path.clone());
        assert_eq!(a.flush_checked(), Ok(()));
        a.set(|s| s.output_volume = 5);
        assert_eq!(a.flush_checked(), Ok(()));
        assert_eq!(a.flush_checked(), Ok(()));
        assert!(a.take_error().is_none());
        assert_eq!(AsioSettings::read(&path).unwrap().output_volume, 5);
        drop(a);
        cleanup(&path);
    }

    #[test]
    fn inert_flush_checked_succeeds_without_touching_disk() {
        let s = SharedSettings::inert();
        s.set(|s| s.output_volume = 9);
        assert_eq!(s.flush_checked(), Ok(()));
        assert!(s.take_error().is_none());
        assert_eq!(s.get().output_volume, 9);
    }

    #[cfg(windows)]
    fn share_name(tag: &str) -> String {
        format!(
            "Local\\MarqueeAsioVolume.settings-test.{}.{tag}",
            std::process::id()
        )
    }

    #[cfg(windows)]
    #[test]
    fn only_the_creator_seeds_the_live_levels() {
        let path = temp_path("seed");
        let a = SharedSettings::load_from(path.clone());
        a.set(|s| {
            s.output_volume = 40;
            s.loopback_volume = 70;
        });
        let name = share_name("seed");
        let Some(first) = a.join_volume(VolumeShare::create_or_open_named(&name)) else {
            return; // no shared-memory access in this environment
        };
        assert_eq!(first.output_gain(), percent_to_gain(40));
        assert_eq!(first.loopback_gain(), percent_to_gain(70));

        // A second app with different saved levels joins without moving them.
        let b = SharedSettings::load_from(temp_path("seed-peer"));
        b.set(|s| s.output_volume = 90);
        let second = b
            .join_volume(VolumeShare::create_or_open_named(&name))
            .unwrap();
        assert_eq!(second.output_gain(), percent_to_gain(40));
        drop((first, second, a, b));
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(windows)]
    #[test]
    fn set_volume_clamps_and_reaches_both_the_block_and_the_file() {
        let path = temp_path("set-volume");
        let s = SharedSettings::load_from(path.clone());
        let Some((v, _)) = VolumeShare::create_or_open_named(&share_name("set")) else {
            return;
        };
        assert_eq!(s.set_volume(Some(&v), true, 55), 55);
        assert_eq!(v.output_gain(), percent_to_gain(55));
        assert_eq!(s.set_volume(Some(&v), false, -5), 0);
        assert_eq!(v.loopback_gain(), percent_to_gain(0));
        let over = MAX_PERCENT as i32 + 50;
        assert_eq!(s.set_volume(Some(&v), true, over), MAX_PERCENT);
        assert_eq!(v.output_gain(), percent_to_gain(MAX_PERCENT));
        // Without a block it still saves.
        assert_eq!(s.set_volume(None, false, 30), 30);
        s.flush();
        let disk = AsioSettings::read(&path).unwrap();
        assert_eq!(
            (disk.output_volume, disk.loopback_volume),
            (MAX_PERCENT, 30)
        );
        drop(s);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("lock"));
    }

    fn temp_path(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "marquee-asio-settings-{}-{tag}-{:?}.json",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn defaults_are_unity_and_auto_buffer() {
        let s = AsioSettings::default();
        assert_eq!(s.output_volume, 100);
        assert_eq!(s.loopback_volume, 100);
        assert_eq!(s.buffer_frames, 0);
        assert!(!s.mirror_enabled);
    }

    #[test]
    fn tolerates_unknown_and_missing_fields() {
        // A peer on a different version must degrade to defaults, not fail.
        let json = r#"{ "output_asio_driver": "drv-1", "future_field": 42 }"#;
        let s: AsioSettings = serde_json::from_str(json).unwrap();
        assert_eq!(s.output_asio_driver, "drv-1");
        assert_eq!(s.output_volume, 100);
        assert_eq!(s.buffer_frames, 0);
    }

    #[test]
    fn normalize_clamps_out_of_range_values() {
        let mut s = AsioSettings {
            output_volume: 5000,
            loopback_volume: 201,
            buffer_frames: 999, // not an offered choice
            log_level: String::new(),
            mirror_enabled: true,
            mirror_device_id: String::new(), // no device -> can't be enabled
            ..Default::default()
        };
        s.normalize();
        assert_eq!(s.output_volume, MAX_PERCENT);
        assert_eq!(s.loopback_volume, MAX_PERCENT);
        assert_eq!(s.buffer_frames, 0);
        assert_eq!(s.log_level, "info");
        assert!(!s.mirror_enabled);
    }

    #[test]
    fn buffer_choices_include_low_latency_sizes() {
        assert!(BUFFER_CHOICES.contains(&16));
        assert!(BUFFER_CHOICES.contains(&32));
        for frames in [16u32, 32, 64] {
            let mut s = AsioSettings {
                buffer_frames: frames,
                ..Default::default()
            };
            s.normalize();
            assert_eq!(s.buffer_frames, frames);
            assert_eq!(s.to_config(None).buffer_frames, frames);
        }
    }

    #[test]
    fn to_config_carries_the_user_choices() {
        let s = AsioSettings {
            output_asio_driver: "Focusrite USB ASIO".into(),
            buffer_frames: 256,
            mirror_enabled: true,
            mirror_device_id: "obs-cable".into(),
            output_volume: 80,
            loopback_volume: 60,
            log_level: "debug".into(),
            revision: 7,
        };
        let c = s.to_config(Some(("g-1", "SDVX")));
        assert_eq!(c.output_asio_driver, "Focusrite USB ASIO");
        assert_eq!(c.buffer_frames, 256);
        assert!(c.mirror_enabled);
        assert_eq!(c.output_volume, 80);
        assert_eq!(c.loopback_volume, 60);
        assert_eq!(c.game_id, "g-1");
        assert_eq!(c.game_name, "SDVX");
    }

    #[test]
    fn to_config_disables_a_mirror_with_no_device() {
        let s = AsioSettings {
            mirror_enabled: true,
            ..Default::default()
        };
        assert!(!s.to_config(None).mirror_enabled);
    }

    #[test]
    fn revisions_are_monotonic() {
        // Even from a future revision, the next one is strictly greater — a
        // clock that jumped backwards must not let two writes collide.
        assert!(next_revision(0) > 0);
        assert!(next_revision(u64::MAX / 2) > u64::MAX / 2);
    }

    #[test]
    fn set_persists_and_survives_a_reload() {
        let path = temp_path("persist");
        {
            let s = SharedSettings::load_from(path.clone());
            s.set(|s| {
                s.output_volume = 42;
                s.output_asio_driver = "drv-1".into();
            });
            s.flush();
            assert_eq!(s.get().output_volume, 42);
        }
        let reloaded = SharedSettings::load_from(path.clone());
        assert_eq!(reloaded.get().output_volume, 42);
        assert_eq!(reloaded.get().output_asio_driver, "drv-1");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn drop_flushes_a_queued_write() {
        // A change made moments before shutdown must still reach disk; the
        // debounce alone would lose it.
        let path = temp_path("drop-flush");
        {
            let s = SharedSettings::load_from(path.clone());
            s.set(|s| s.loopback_volume = 33);
        }
        assert_eq!(AsioSettings::read(&path).unwrap().loopback_volume, 33);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn poll_reports_a_peer_write_but_not_our_own() {
        let path = temp_path("poll");
        let mine = SharedSettings::load_from(path.clone());
        mine.set(|s| s.output_volume = 70);
        mine.flush();

        // Our own write is not a change to react to.
        assert_eq!(mine.poll(), None);

        // A peer writing the file is.
        let peer = SharedSettings::load_from(path.clone());
        peer.set(|s| s.output_volume = 25);
        peer.flush();

        let seen = mine.poll().expect("peer write should surface");
        assert_eq!(seen.output_volume, 25);
        assert_eq!(mine.get().output_volume, 25);
        // ...and only once.
        assert_eq!(mine.poll(), None);

        drop(peer);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn poll_ignores_the_file_while_our_write_is_queued() {
        // The mid-drag case: the file still holds the old value, and reacting
        // to it would snap the fader back under the user's finger.
        let path = temp_path("poll-pending");
        let s = SharedSettings::load_from(path.clone());
        s.set(|s| s.output_volume = 10);
        s.flush();

        s.set(|s| s.output_volume = 90); // queued, not yet written
        assert_eq!(s.poll(), None);
        assert_eq!(s.get().output_volume, 90);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn corrupt_file_recovers_on_write_and_drop_exits_quickly() {
        let path = temp_path("corrupt-heal");
        std::fs::write(&path, "{ not valid json").unwrap();
        let started = std::time::Instant::now();
        {
            let s = SharedSettings::load_from(path.clone());
            s.set(|s| s.output_volume = 75);
        }
        assert!(
            started.elapsed() < std::time::Duration::from_millis(500),
            "drop stalled waiting for debounce/backoff"
        );
        let healed = AsioSettings::read(&path).expect("corrupt file should be healed");
        assert_eq!(healed.output_volume, 75);
        let _ = std::fs::remove_file(&path);
    }
}
