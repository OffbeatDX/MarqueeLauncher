//! Coalescing background config writer.
//!
//! Saves are serialized on the calling thread and handed to a dedicated writer
//! thread that coalesces them within a ~300 ms window, then writes via the
//! crash-safe temp + fsync + rename path. `flush_checked()` forces pending
//! writes out synchronously (bounded by a 5 s timeout) and reports any errors.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::io::write_bytes;

const WINDOW: Duration = Duration::from_millis(300);
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

enum Msg {
    Queue { path: PathBuf, bytes: Vec<u8> },
    Flush(Sender<Vec<String>>),
}

static SENDER: Mutex<Option<Sender<Msg>>> = Mutex::new(None);

fn sender() -> Sender<Msg> {
    let mut slot = SENDER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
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
}

/// Enqueue serialized bytes for a coalesced background write to `path`.
pub fn queue(path: PathBuf, bytes: Vec<u8>) {
    let _ = sender().send(Msg::Queue { path, bytes });
}

/// Force an immediate synchronous write of everything pending (bounded by a
/// timeout so a stuck disk can't wedge quit/launch). A no-op if nothing was
/// ever queued this session.
pub fn flush() {
    let _ = flush_checked();
}

/// [`flush`], returning any per-file write errors (or a timeout message).
pub fn flush_checked() -> Result<(), Vec<String>> {
    let tx = SENDER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(tx) = tx else {
        return Ok(());
    };
    let (ack, done) = mpsc::channel();
    if tx.send(Msg::Flush(ack)).is_err() {
        return Err(vec!["Couldn't reach the config writer thread.".into()]);
    }
    match done.recv_timeout(FLUSH_TIMEOUT) {
        Ok(errors) if errors.is_empty() => Ok(()),
        Ok(errors) => Err(errors),
        Err(_) => Err(vec![format!(
            "Timed out waiting {} s for config saves to finish.",
            FLUSH_TIMEOUT.as_secs()
        )]),
    }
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

fn note_failure(file: &str, e: &str) -> String {
    let line = format!("Couldn't save {file}: {e}");
    let prefix = format!("Couldn't save {file}:");
    let mut f = FAILURES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f.retain(|l| !l.starts_with(&prefix));
    f.push(line.clone());
    line
}

fn writer_loop(rx: Receiver<Msg>) {
    let mut pending: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new();
    let mut known_good: HashSet<PathBuf> = HashSet::new();
    let mut deadline: Option<Instant> = None;

    loop {
        let msg = match deadline {
            Some(d) => {
                let now = Instant::now();
                if now >= d {
                    flush_pending(&mut pending, &mut known_good, false);
                    deadline = None;
                    continue;
                }
                match rx.recv_timeout(d - now) {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => {
                        flush_pending(&mut pending, &mut known_good, false);
                        deadline = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => {
                        flush_pending(&mut pending, &mut known_good, false);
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
            Msg::Queue { path, bytes } => {
                pending.insert(path, bytes);
                // Only arm the window on the first dirty file; don't push the
                // deadline out on every write, so a sustained burst still lands
                // within WINDOW of its first change.
                deadline.get_or_insert_with(|| Instant::now() + WINDOW);
            }
            Msg::Flush(ack) => {
                let errors = flush_pending(&mut pending, &mut known_good, true);
                deadline = None;
                let _ = ack.send(errors);
            }
        }
    }
}

fn flush_pending(
    pending: &mut BTreeMap<PathBuf, Vec<u8>>,
    known_good: &mut HashSet<PathBuf>,
    keep_failed: bool,
) -> Vec<String> {
    let mut errors = Vec::new();
    let batch = std::mem::take(pending);
    for (path, bytes) in batch {
        // Runtime files are written by the launcher itself, so backing up an
        // existing file before overwriting is safe once seen or written.
        let mut kg = known_good.contains(&path) || path.exists();
        if let Err(e) = write_bytes(&path, &bytes, &mut kg) {
            log::error!("config-writer: failed to save {}: {e}", path.display());
            let file = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            errors.push(note_failure(&file, &e));
            if keep_failed {
                pending.insert(path, bytes);
            }
        } else if kg {
            known_good.insert(path);
        }
    }
    errors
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
