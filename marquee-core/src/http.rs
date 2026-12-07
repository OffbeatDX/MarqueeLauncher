use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// (connect, response, body) timeouts in seconds.
type Profile = (u64, u64, u64);

/// One agent per timeout profile, reused for the process lifetime. ureq builds
/// its TLS connector lazily per agent, and that walks the system trust store —
/// the expensive part — so a fresh agent per request would redo it every time.
/// Agents are cheap `Arc` clones.
///
/// `body_secs` bounds the *whole* body download (ureq 3 has no per-read idle
/// timeout), so size it for the largest payload the caller expects.
pub fn agent(connect_secs: u64, response_secs: u64, body_secs: u64) -> ureq::Agent {
    static AGENTS: OnceLock<Mutex<HashMap<Profile, ureq::Agent>>> = OnceLock::new();
    let key = (connect_secs, response_secs, body_secs);
    let mut agents = AGENTS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    agents
        .entry(key)
        .or_insert_with(|| build(connect_secs, response_secs, body_secs))
        .clone()
}

fn build(connect_secs: u64, response_secs: u64, body_secs: u64) -> ureq::Agent {
    let version = option_env!("APP_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"));
    // Windows uses the native TLS stack and system store (corporate/AV roots
    // included). Non-Windows builds use rustls with the OS certificate verifier
    // so Linux binaries carry no OpenSSL system-library dependency.
    #[cfg(windows)]
    let provider = TlsProvider::NativeTls;
    #[cfg(not(windows))]
    let provider = TlsProvider::Rustls;
    let tls = TlsConfig::builder()
        .provider(provider)
        .root_certs(RootCerts::PlatformVerifier)
        .build();
    ureq::Agent::config_builder()
        .https_only(true)
        .user_agent(format!("MarqueeLauncher/{version}"))
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(connect_secs)))
        .timeout_send_request(Some(Duration::from_secs(response_secs)))
        .timeout_recv_response(Some(Duration::from_secs(response_secs)))
        .timeout_recv_body(Some(Duration::from_secs(body_secs)))
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    /// Hits the network: `cargo test -p marquee-slint http -- --ignored`.
    /// Proves TLS against the Windows store and the body API the updater uses.
    #[test]
    #[ignore]
    fn fetches_github_release_over_native_tls() {
        let body = super::agent(10, 30, 30)
            .get("https://api.github.com/repos/spice2x/spice2x.github.io/releases/latest")
            .call()
            .unwrap()
            .body_mut()
            .read_to_string()
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert!(v.get("assets").and_then(|a| a.as_array()).is_some());
    }
}
