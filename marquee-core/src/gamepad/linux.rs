//! Linux joydev. The shared input loop handles binding, repeats and pause/resume.
use super::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

struct Pad {
    file: File,
    id: String,
    name: String,
    buttons: Vec<bool>,
    axes: Vec<f64>,
    reports: u64,
}

impl DeviceState for Pad {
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

impl Pad {
    fn open(index: usize) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(format!("/dev/input/js{index}"))?;
        let read = |key| {
            std::fs::read_to_string(format!("/sys/class/input/js{index}/device/{key}"))
                .unwrap_or_default()
                .trim()
                .to_owned()
        };
        let name = read("name");
        let id = format!("{name} ({}:{})", read("id/vendor"), read("id/product"));
        Ok(Self {
            file,
            id,
            name,
            buttons: vec![],
            axes: vec![],
            reports: 0,
        })
    }

    fn drain(&mut self) -> io::Result<()> {
        // js_event is 4 bytes timestamp, i16 value, u8 type, u8 number.
        let mut bytes = [0; 8];
        for _ in 0..256 {
            match self.file.read_exact(&mut bytes) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            }
            let n = usize::from(bytes[7]);
            let value = i16::from_ne_bytes([bytes[4], bytes[5]]);
            match bytes[6] & !0x80 {
                1 => {
                    self.buttons.resize(self.buttons.len().max(n + 1), false);
                    self.buttons[n] = value != 0;
                }
                2 => {
                    self.axes.resize(self.axes.len().max(n + 1), 0.);
                    self.axes[n] = (f64::from(value) / 32767.).clamp(-1., 1.);
                }
                _ => continue,
            }
            self.reports += 1;
        }
        Ok(())
    }
}

struct Joydev {
    scan: Instant,
}
impl Backend for Joydev {
    type Dev = Pad;
    fn drain(&mut self, open: &mut HashMap<usize, Pad>, notify: &impl Fn(DeviceEvent), _: bool) {
        open.retain(|_, pad| {
            if pad.drain().is_ok() {
                return true;
            }
            notify(DeviceEvent::Disconnected {
                id: pad.id.clone(),
                name: pad.name.clone(),
            });
            false
        });
        if Instant::now() < self.scan {
            return;
        }
        self.scan = Instant::now() + Duration::from_secs(1);
        let Ok(entries) = std::fs::read_dir("/dev/input") else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(i) = name
                .to_str()
                .and_then(|s| s.strip_prefix("js"))
                .and_then(|s| s.parse().ok())
            else {
                continue;
            };
            let std::collections::hash_map::Entry::Vacant(slot) = open.entry(i) else {
                continue;
            };
            if let Ok(mut pad) = Pad::open(i) {
                if pad.drain().is_err() {
                    continue;
                }
                notify(DeviceEvent::Connected {
                    id: pad.id.clone(),
                    name: pad.name.clone(),
                });
                slot.insert(pad);
            }
        }
    }

    fn wait(&mut self, open: &HashMap<usize, Pad>, timeout: Duration, _: bool) {
        let mut fds: Vec<_> = open
            .values()
            .map(|pad| libc::pollfd {
                fd: pad.file.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: the slice and borrowed file descriptors live through this bounded poll.
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as _, timeout.as_millis() as i32);
        }
    }
}

pub(super) fn run(
    shared: Arc<Mutex<Shared>>,
    paused: impl Fn() -> bool,
    on_action: impl Fn(Action, Origin),
    on_device: impl Fn(DeviceEvent),
) {
    run_loop(
        Joydev {
            scan: Instant::now(),
        },
        HashMap::new(),
        shared,
        paused,
        on_action,
        on_device,
    );
}
