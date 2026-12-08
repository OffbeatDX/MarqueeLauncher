//! Kiosk PIN: salted SHA-256. This is a shoulder-surf deterrent, NOT security.
//! Recovery = delete the `kiosk_pin` line from settings.json (the JSON5-tolerant
//! loader makes hand-editing safe).

use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Wrong PINs allowed in a row before entry locks.
pub const FREE_TRIES: u32 = 5;
/// Initial lockout duration; each wrong PIN after it doubles up to `MAX_LOCK`.
const FIRST_LOCK: Duration = Duration::from_secs(30);
const MAX_LOCK: Duration = Duration::from_secs(15 * 60);

/// Consecutive wrong PINs and the lockout they earned (in-memory only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Lockout {
    failures: u32,
    until: Option<Instant>,
}

impl Lockout {
    pub const fn new() -> Self {
        Self {
            failures: 0,
            until: None,
        }
    }

    /// Whole seconds left (rounded up) before entry reopens; 0 when open.
    pub fn remaining(&self, now: Instant) -> u64 {
        self.until.map_or(0, |until| {
            let left = until.saturating_duration_since(now);
            left.as_secs() + u64::from(left.subsec_nanos() > 0)
        })
    }

    pub fn fail(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if let Some(wait) = lock_duration(self.failures) {
            self.until = now.checked_add(wait);
        }
    }

    pub fn succeed(&mut self) {
        *self = Self::new();
    }
}

/// How long the `failures`-th wrong PIN in a row locks entry for.
pub fn lock_duration(failures: u32) -> Option<Duration> {
    let past = failures.checked_sub(FREE_TRIES)?;
    let wait = FIRST_LOCK.saturating_mul(1u32 << past.min(16));
    Some(wait.min(MAX_LOCK))
}

/// The PIN pad's error line while entry is locked.
pub fn lock_message(secs: u64) -> String {
    let wait = if secs >= 60 {
        format!("{}:{:02}", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    };
    format!("Too many wrong PINs. Try again in {wait}.")
}

/// The "Stay unlocked" choices: grace seconds and label.
pub const UNLOCK_CHOICES: &[(u32, &str)] = &[
    (0, "Every action"),
    (60, "1 minute"),
    (300, "5 minutes"),
    (900, "15 minutes"),
    (u32::MAX, "Until app closes"),
];

pub fn index_to_secs(i: i32) -> u32 {
    usize::try_from(i)
        .ok()
        .and_then(|i| UNLOCK_CHOICES.get(i))
        .map_or(0, |&(secs, _)| secs)
}

/// Unlisted values map to the longest grace choice.
pub fn secs_to_index(s: u32) -> i32 {
    UNLOCK_CHOICES
        .iter()
        .position(|&(secs, _)| secs == s)
        .unwrap_or(UNLOCK_CHOICES.len() - 1) as i32
}

/// 4–6 ASCII digits.
pub fn valid_pin(s: &str) -> bool {
    let len = s.chars().count();
    (4..=6).contains(&len) && s.chars().all(|c| c.is_ascii_digit())
}

/// Build a `"<salt-hex>$<sha256(salt||pin)-hex>"` record for a fresh salt.
pub fn make_record(pin: &str) -> String {
    let salt = Uuid::new_v4().simple().to_string();
    let hash = hash_with(&salt, pin);
    format!("{salt}${hash}")
}

/// True when `pin` matches the stored record.
pub fn verify(record: &str, pin: &str) -> bool {
    let Some((salt, hash)) = record.split_once('$') else {
        return false;
    };
    if salt.is_empty() || hash.is_empty() {
        return false;
    }
    ct_eq(hash_with(salt, pin).as_bytes(), hash.as_bytes())
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hash_with(salt: &str, pin: &str) -> String {
    let mut h = Sha256::new();
    h.update(salt.as_bytes());
    h.update(pin.as_bytes());
    hex(&h.finalize())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_verifies_correct_pin() {
        let rec = make_record("1234");
        assert!(verify(&rec, "1234"));
    }

    #[test]
    fn wrong_pin_fails() {
        let rec = make_record("1234");
        assert!(!verify(&rec, "4321"));
        assert!(!verify(&rec, "12345"));
    }

    #[test]
    fn distinct_salts_give_distinct_records() {
        assert_ne!(make_record("1234"), make_record("1234"));
    }

    #[test]
    fn malformed_records_reject() {
        assert!(!verify("", "1234"));
        assert!(!verify("nodollar", "1234"));
        assert!(!verify("$onlyhash", "1234"));
        assert!(!verify("onlysalt$", "1234"));
    }

    #[test]
    fn valid_pin_length_and_digits() {
        assert!(valid_pin("1234"));
        assert!(valid_pin("123456"));
        assert!(!valid_pin("123"));
        assert!(!valid_pin("1234567"));
        assert!(!valid_pin("12a4"));
        assert!(!valid_pin(""));
    }

    #[test]
    fn ct_eq_checks_lengths_and_bits() {
        assert!(ct_eq(b"", b""));
        assert!(ct_eq(b"abcdef", b"abcdef"));
        assert!(!ct_eq(b"abcdef", b"abcdeg"));
        assert!(!ct_eq(b"abc", b"abcd"));
    }

    #[test]
    fn lockout_exponential_backoff_and_reset() {
        for f in 0..FREE_TRIES {
            assert_eq!(lock_duration(f), None);
        }
        assert_eq!(lock_duration(FREE_TRIES), Some(Duration::from_secs(30)));
        assert_eq!(lock_duration(FREE_TRIES + 1), Some(Duration::from_secs(60)));
        assert_eq!(
            lock_duration(FREE_TRIES + 2),
            Some(Duration::from_secs(120))
        );
        assert_eq!(lock_duration(FREE_TRIES + 10), Some(MAX_LOCK));

        let t0 = Instant::now();
        let mut l = Lockout::new();
        for _ in 0..(FREE_TRIES - 1) {
            l.fail(t0);
            assert_eq!(l.remaining(t0), 0);
        }
        l.fail(t0);
        assert_eq!(l.remaining(t0), 30);
        assert_eq!(l.remaining(t0 + Duration::from_millis(500)), 30);
        assert_eq!(l.remaining(t0 + Duration::from_secs(30)), 0);
        l.succeed();
        l.fail(t0);
        assert_eq!(l.remaining(t0), 0);
    }

    #[test]
    fn lock_messages_and_unlock_choices() {
        assert_eq!(lock_message(12), "Too many wrong PINs. Try again in 12s.");
        assert_eq!(lock_message(95), "Too many wrong PINs. Try again in 1:35.");
        assert_eq!(index_to_secs(0), 0);
        assert_eq!(index_to_secs(2), 300);
        assert_eq!(index_to_secs(99), 0);
        assert_eq!(secs_to_index(0), 0);
        assert_eq!(secs_to_index(300), 2);
        assert_eq!(secs_to_index(1234), (UNLOCK_CHOICES.len() - 1) as i32);
    }
}
