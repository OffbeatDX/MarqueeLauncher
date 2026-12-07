//! Coalescing background config writer.
//!
//! Every favorite-toggle, reorder, keybind edit, and game start/exit used to
//! serialize the whole file and `fsync` it synchronously on the UI thread —
//! hitching the event loop and burning SSD writes on key-repeat paths.
//!
//! Saves are now serialized on the UI thread (cheap) and handed to a dedicated
//! writer thread that coalesces them: the first dirty file arms a ~300 ms window,
//! and when it elapses every pending file is written once via the same crash-safe
//! temp + fsync + rename path. A held key that fires 30 saves collapses to one
//! disk write. `flush()` forces an immediate synchronous write of everything
//! pending — called on quit and before launching a game so a hard power-cut can't
//! lose committed edits.
//!
//! All producers run on the UI thread (config lives behind an `Rc`), so the
//! sender lives in a thread-local and the writer thread is spawned on first use.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::io::{write_bytes, PersistedFile};
use super::schema::{Library, Settings, Stats};

/// Fixed coalescing window. Chosen as a max-latency bound rather than a reset-on-
/// each-write debounce: data reaches disk within ~300 ms of the *first* change even
/// during a sustained key-repeat burst, which keeps the power-cut loss window small
/// while still collapsing a burst of saves into a handful of writes.
const WINDOW: Duration = Duration::from_millis(300);

#[derive(Clone, Copy)]
pub enum Which {
    Settings = 0,
    Library = 1,
    Stats = 2,
}

enum Msg {
    Queue { which: usize, bytes: Vec<u8> },
    Flush(Sender<()>),
}

thread_local! {
    static SENDER: RefCell<Option<Sender<Msg>>> = const { RefCell::new(None) };
}

fn sender() -> Sender<Msg> {
    SENDER.with(|s| {
        let mut slot = s.borrow_mut();
        slot.get_or_insert_with(|| {
            let (tx, rx) = mpsc::channel::<Msg>();
            if let Err(e) = std::thread::Builder::new()
                .name("config-writer".into())
                .spawn(move || writer_loop(rx))
            {
                log::error!("config-writer: failed to spawn writer thread: {e}");
                note_failure("settings", &format!("writer thread unavailable: {e}"));
            }
            tx
        })
        .clone()
    })
}

/// Enqueue serialized bytes for a coalesced background write.
pub fn queue(which: Which, bytes: Vec<u8>) {
    let _ = sender().send(Msg::Queue {
        which: which as usize,
        bytes,
    });
}

/// Force an immediate synchronous write of everything pending and block until it
/// completes (bounded by a timeout so a stuck disk can't wedge quit/launch).
/// A no-op if nothing was ever queued this session.
pub fn flush() {
    SENDER.with(|s| {
        if let Some(tx) = s.borrow().as_ref() {
            let (ack, done) = mpsc::channel();
            if tx.send(Msg::Flush(ack)).is_ok() {
                let _ = done.recv_timeout(Duration::from_secs(5));
            }
        }
    });
}

/// Writes that failed on the writer thread, for the UI to report: the
/// queueing side already returned Ok, so nobody else would know.
static FAILURES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// The background writes that have failed since the last call, one line per
/// file (the latest error for each).
pub fn take_failures() -> Vec<String> {
    std::mem::take(
        &mut *FAILURES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

fn note_failure(file: &str, e: &str) {
    let mut f = FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let line = format!("Couldn't save {file}: {e}");
    let prefix = format!("Couldn't save {file}:");
    f.retain(|l| !l.starts_with(&prefix));
    f.push(line);
}

fn path_for(which: usize) -> PathBuf {
    let name = match which {
        0 => <Settings as PersistedFile>::FILE_NAME,
        1 => <Library as PersistedFile>::FILE_NAME,
        _ => <Stats as PersistedFile>::FILE_NAME,
    };
    super::config_dir().join(name)
}

fn writer_loop(rx: Receiver<Msg>) {
    let mut pending: [Option<Vec<u8>>; 3] = [None, None, None];
    // Whatever is on disk at runtime is what the launcher itself last wrote, so it
    // is safe to back up before the next overwrite.
    let mut known_good = [true; 3];
    let mut deadline: Option<Instant> = None;

    loop {
        let msg = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    flush_pending(&mut pending, &mut known_good);
                    deadline = None;
                    continue;
                }
                match rx.recv_timeout(d - now) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => {
                        flush_pending(&mut pending, &mut known_good);
                        deadline = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        flush_pending(&mut pending, &mut known_good);
                        return;
                    }
                }
            }
            None => match rx.recv() {
                Ok(m) => m,
                Err(_) => return,
            },
        };

        match msg {
            Msg::Queue { which, bytes } => {
                pending[which] = Some(bytes);
                // Only arm the window on the first dirty file; don't push the
                // deadline out on every write, so a sustained burst still lands
                // within WINDOW of its first change.
                deadline.get_or_insert_with(|| Instant::now() + WINDOW);
            }
            Msg::Flush(ack) => {
                flush_pending(&mut pending, &mut known_good);
                deadline = None;
                let _ = ack.send(());
            }
        }
    }
}

fn flush_pending(pending: &mut [Option<Vec<u8>>; 3], known_good: &mut [bool; 3]) {
    for i in 0..3 {
        if let Some(bytes) = pending[i].take() {
            let path = path_for(i);
            if let Err(e) = write_bytes(&path, &bytes, &mut known_good[i]) {
                log::error!("config-writer: failed to save {}: {e}", path.display());
                let file = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                note_failure(&file, &e.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_keep_the_latest_per_file_until_taken() {
        let _ = take_failures();
        note_failure("settings.json", "disk full");
        note_failure("library.json", "access denied");
        note_failure("settings.json", "still full");
        assert_eq!(
            take_failures(),
            [
                "Couldn't save library.json: access denied",
                "Couldn't save settings.json: still full",
            ]
        );
        assert!(take_failures().is_empty());
    }
}
