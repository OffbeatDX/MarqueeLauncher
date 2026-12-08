//! Shared xorshift Fisher-Yates shuffle. Deterministic per seed — used by the
//! second-screen random keypad and attract-mode shuffle.

const GOLDEN: u64 = 0x9E37_79B9_7F4A_7C15;

pub fn time_seed() -> u64 {
    let s = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(GOLDEN);
    if s == 0 {
        GOLDEN
    } else {
        s
    }
}

pub fn shuffle<T>(v: &mut [T], seed: u64) {
    let mut seed = if seed == 0 { GOLDEN } else { seed };
    for i in (1..v.len()).rev() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        let j = (seed % (i as u64 + 1)) as usize;
        v.swap(i, j);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shuffle_is_a_permutation() {
        let mut v: Vec<i32> = (0..10).collect();
        shuffle(&mut v, 12345);
        let mut sorted = v.clone();
        sorted.sort();
        assert_eq!(sorted, (0..10).collect::<Vec<_>>());
    }

    #[test]
    fn shuffle_is_deterministic_per_seed() {
        let mut a: Vec<i32> = (0..20).collect();
        let mut b: Vec<i32> = (0..20).collect();
        shuffle(&mut a, 999);
        shuffle(&mut b, 999);
        assert_eq!(a, b);
        let mut c: Vec<i32> = (0..20).collect();
        shuffle(&mut c, 1000);
        assert_ne!(a, c);
    }

    #[test]
    fn zero_seed_does_not_panic_and_permutes() {
        let mut v: Vec<i32> = (0..5).collect();
        shuffle(&mut v, 0);
        let mut sorted = v.clone();
        sorted.sort();
        assert_eq!(sorted, vec![0, 1, 2, 3, 4]);
    }
}
