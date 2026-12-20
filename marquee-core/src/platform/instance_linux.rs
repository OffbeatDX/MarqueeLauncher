//! An abstract socket needs neither a writable install directory nor stale-lock cleanup.
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};

pub struct InstanceGuard(Option<UnixDatagram>);

impl InstanceGuard {
    pub fn set_on_raise(&self, cb: impl Fn() + Send + 'static) {
        let Some(socket) = self.0.as_ref().and_then(|s| s.try_clone().ok()) else {
            return;
        };
        std::thread::spawn(move || {
            while socket.recv(&mut [0]).is_ok() {
                cb();
            }
        });
    }
}

pub fn single_instance() -> Option<InstanceGuard> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hash = DefaultHasher::new();
    crate::config::config_dir().hash(&mut hash);
    // SAFETY: geteuid has no preconditions or arguments.
    let uid = unsafe { libc::geteuid() };
    let name = format!("MarqueeLauncher-{uid}-{:x}", hash.finish());
    let addr = SocketAddr::from_abstract_name(name).expect("short abstract socket name");
    match UnixDatagram::bind_addr(&addr) {
        Ok(socket) => Some(InstanceGuard(Some(socket))),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            if let Ok(socket) = UnixDatagram::unbound() {
                let _ = socket.set_nonblocking(true);
                let _ = socket.send_to_addr(&[1], &addr);
            }
            None
        }
        Err(e) => {
            log::warn!("Cannot reserve launcher socket: {e}");
            Some(InstanceGuard(None))
        }
    }
}
