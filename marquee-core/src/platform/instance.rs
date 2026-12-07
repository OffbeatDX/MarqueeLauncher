//! One launcher per user.
//!
//! Windows: a named mutex; a second launch finds the first one's window and
//! brings it to the front itself.
//!
//! Unix: a socket in the user's runtime directory (`$XDG_RUNTIME_DIR`, else
//! `/tmp/marquee-launcher-<uid>.sock`). The first instance binds it; a second
//! launch connects, writes `show`, and exits, and the first instance's accept
//! thread hands that to the UI thread ([`InstanceGuard::set_on_raise`]). A
//! socket left by a crash refuses connections, so it is removed and bound
//! again.
//!
//! Either way, failing to set the guard up never stops the launcher starting.

/// Holds the single-instance mutex for the process lifetime.
#[cfg(windows)]
pub struct InstanceGuard(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
impl Drop for InstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: The guard owns this handle from CreateMutexW and closes
            // it once, here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}

#[cfg(windows)]
impl InstanceGuard {
    /// Windows raises the running window from the second launch itself
    /// (see [`single_instance`]), so there is nothing to listen for.
    pub fn set_on_raise(&self, _cb: impl Fn() + Send + 'static) {}
}

/// `None` when another launcher is already running; that one is brought to the
/// front instead, since launching it again is how a user asks to see it.
#[cfg(windows)]
pub fn single_instance() -> Option<InstanceGuard> {
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE,
    };
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let name = wide("Local\\MarqueeLauncher");
    // SAFETY: name is NUL-terminated and outlives the call; a null
    // security-attributes pointer means the defaults.
    let h = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // SAFETY: No preconditions. Read right after CreateMutexW, before any other
    // call can change the thread's last error.
    let err = unsafe { GetLastError() };
    // ACCESS_DENIED: an elevated instance owns it and we can't open it.
    if !h.is_null() && err != ERROR_ALREADY_EXISTS {
        return Some(InstanceGuard(h));
    }
    if h.is_null() && err != ERROR_ACCESS_DENIED {
        return Some(InstanceGuard(h)); // mutex unavailable; don't refuse to start
    }
    // SAFETY: h, if non-null, is ours from CreateMutexW and is closed only here
    // (this path never wraps it in a guard). title is NUL-terminated and
    // outlives FindWindowW; the other instance's hwnd is only passed to calls
    // that validate it.
    unsafe {
        if !h.is_null() {
            windows_sys::Win32::Foundation::CloseHandle(h);
        }
        let title = wide(crate::touch::MAIN_WINDOW_TITLE);
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if !hwnd.is_null() {
            if IsIconic(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            SetForegroundWindow(hwnd);
        }
    }
    None
}

#[cfg(unix)]
pub use unix::single_instance;

#[cfg(unix)]
mod unix {
    use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::Mutex;

    /// Keeps the socket while the launcher runs; removes it at exit. `path`
    /// is `None` for the no-op guard handed out when the socket couldn't be
    /// set up.
    pub struct InstanceGuard {
        pub(super) path: Option<PathBuf>,
        pub(super) listener: Mutex<Option<UnixListener>>,
    }

    impl Drop for InstanceGuard {
        fn drop(&mut self) {
            if let Some(p) = &self.path {
                let _ = std::fs::remove_file(p);
            }
        }
    }

    impl InstanceGuard {
        fn noop() -> Self {
            InstanceGuard {
                path: None,
                listener: Mutex::new(None),
            }
        }

        /// Start listening for later launches: `cb` runs (on the accept
        /// thread) each time one asks to be shown. Only the first call
        /// starts a listener.
        pub fn set_on_raise(&self, cb: impl Fn() + Send + 'static) {
            let listener = self
                .listener
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            let Some(listener) = listener else {
                return;
            };
            let spawned = std::thread::Builder::new()
                .name("single-instance".into())
                .spawn(move || {
                    for conn in listener.incoming() {
                        let Ok(conn) = conn else {
                            continue;
                        };
                        let _ = conn.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                        // Capped, so a stray client can't make us buffer without end.
                        let mut line = String::new();
                        let _ = BufReader::new(conn.take(64)).read_line(&mut line);
                        if line.trim() == "show" {
                            cb();
                        }
                    }
                });
            if let Err(e) = spawned {
                log::warn!("single instance: couldn't start the listener: {e}");
            }
        }
    }

    pub(super) fn socket_path() -> PathBuf {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_dir());
        // SAFETY: geteuid has no preconditions and cannot fail.
        let uid = unsafe { libc::geteuid() };
        super::socket_path_for(runtime, uid)
    }

    /// `None` when another launcher is already running; it has been asked to
    /// show its window.
    pub fn single_instance() -> Option<InstanceGuard> {
        let path = socket_path();
        match UnixStream::connect(&path) {
            Ok(mut s) => {
                let _ = s.write_all(b"show\n");
                let _ = s.flush();
                return None;
            }
            Err(e) if matches!(e.kind(), ErrorKind::ConnectionRefused | ErrorKind::NotFound) => {
                // Nobody listening: a crash left the socket behind, or
                // there is none yet.
                let _ = std::fs::remove_file(&path);
            }
            Err(e) => {
                log::warn!(
                    "single instance: off for this run ({}: {e})",
                    path.display()
                );
                return Some(InstanceGuard::noop());
            }
        }
        match UnixListener::bind(&path) {
            Ok(listener) => {
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) =
                    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
                {
                    log::warn!("single instance: couldn't restrict {}: {e}", path.display());
                }
                Some(InstanceGuard {
                    path: Some(path),
                    listener: Mutex::new(Some(listener)),
                })
            }
            Err(e) => {
                log::warn!(
                    "single instance: off for this run (bind {}: {e})",
                    path.display()
                );
                Some(InstanceGuard::noop())
            }
        }
    }
}

/// Where the socket goes: the runtime directory when there is one, else a
/// per-user name in `/tmp`.
#[cfg(any(unix, test))]
fn socket_path_for(runtime_dir: Option<std::path::PathBuf>, uid: u32) -> std::path::PathBuf {
    match runtime_dir {
        Some(d) => d.join("marquee-launcher.sock"),
        None => std::path::PathBuf::from(format!("/tmp/marquee-launcher-{uid}.sock")),
    }
}

#[cfg(test)]
mod tests {
    use super::socket_path_for;
    use std::path::PathBuf;

    #[test]
    fn socket_prefers_the_runtime_dir() {
        assert_eq!(
            socket_path_for(Some(PathBuf::from("/run/user/1000")), 1000),
            PathBuf::from("/run/user/1000").join("marquee-launcher.sock")
        );
        assert_eq!(
            socket_path_for(None, 1000),
            PathBuf::from("/tmp/marquee-launcher-1000.sock")
        );
    }

    #[cfg(unix)]
    #[test]
    fn second_instance_asks_the_first_to_show() {
        use std::os::unix::net::UnixListener;
        use std::sync::mpsc;
        let dir = std::env::temp_dir().join(format!("mq_instance_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.sock");
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let guard = super::unix::InstanceGuard {
            path: Some(path.clone()),
            listener: std::sync::Mutex::new(Some(listener)),
        };
        let (tx, rx) = mpsc::channel();
        guard.set_on_raise(move || {
            let _ = tx.send(());
        });
        let mut s = std::os::unix::net::UnixStream::connect(&path).unwrap();
        std::io::Write::write_all(&mut s, b"show\n").unwrap();
        drop(s);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        drop(guard);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
