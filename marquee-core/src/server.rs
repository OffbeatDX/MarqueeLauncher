//! Lightweight TCP reachability probe for server profiles.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// Attempt a TCP connection to the server's host and port, returning elapsed
/// latency or `None` if unreachable within 3 seconds.
pub fn probe_server(url: &str) -> Option<Duration> {
    let host = crate::segatools::host_of(url);
    if host.is_empty() {
        return None;
    }
    let after_scheme = url
        .trim()
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(url.trim());
    let hostport = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = hostport
        .rsplit_once('@')
        .map(|(_, r)| r)
        .unwrap_or(hostport);
    let port = hostport
        .rsplit_once(':')
        .and_then(|(_, p)| p.parse::<u16>().ok())
        .unwrap_or(if url.trim_start().starts_with("https") {
            443
        } else {
            80
        });
    let Ok(addrs) = (host.as_str(), port).to_socket_addrs() else {
        return None;
    };
    for addr in addrs {
        let start = Instant::now();
        if TcpStream::connect_timeout(&addr, Duration::from_secs(3)).is_ok() {
            return Some(start.elapsed());
        }
    }
    None
}
