//! Lock-free single-producer/single-consumer ring buffer.
//!
//! Carries stereo frames from the loopback tap (which runs on the downstream
//! driver's realtime thread) to the OBS-mirror thread. The mirror is
//! best-effort by design: a full ring drops what doesn't fit and an empty one
//! yields silence, because the realtime producer must never block on the
//! mirror. Neither side takes a lock, so neither can stall the other.
//!
//! # How it works
//!
//! `head` (next to read) and `tail` (next to write) are indices in
//! `0..2 * capacity`: the extra lap tells a full ring (`tail - head ==
//! capacity`) from an empty one (`tail == head`) without a separate count,
//! and unlike free-running counters they never wrap mid-stream, even with a
//! 32-bit `usize`. Only the producer stores `tail` and only the consumer
//! stores `head`. A push copies into the free region (at most two contiguous
//! runs) and then publishes it with a `Release` store of `tail`; a pop
//! `Acquire`s `tail`, so it sees those writes, copies out, and hands the
//! region back with a `Release` store of `head`, which the next push
//! `Acquire`s before writing there again.
//!
//! That only holds with one pusher and one popper at a time. Rather than make
//! callers promise it, each side claims a flag for the duration of its call;
//! a second concurrent pusher (or popper) gets nothing instead of racing.
//! Uncontended, which is the only case the driver produces, that is one
//! uncontended atomic swap per call.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub struct SpscRing<T> {
    buf: Box<[UnsafeCell<T>]>,
    capacity: usize,
    /// Next slot to read, in `0..2 * capacity`. Stored only by the consumer.
    head: AtomicUsize,
    /// Next slot to write, in `0..2 * capacity`. Stored only by the producer.
    tail: AtomicUsize,
    pushing: AtomicBool,
    popping: AtomicBool,
}

// SAFETY: the slots are only touched inside push/pop. The `pushing`/`popping`
// flags allow at most one of each at a time, and the head/tail protocol (see
// the module docs) gives the two disjoint regions with happens-before edges at
// every hand-over, so no slot is ever accessed from two threads at once. `T` is
// moved across threads by value, hence `T: Send`.
unsafe impl<T: Send> Sync for SpscRing<T> {}

impl<T: Copy + Default> SpscRing<T> {
    /// A ring holding up to `capacity` items.
    pub fn new(capacity: usize) -> SpscRing<T> {
        assert!(
            capacity > 0 && capacity <= usize::MAX / 2,
            "ring capacity out of range"
        );
        SpscRing {
            buf: (0..capacity)
                .map(|_| UnsafeCell::new(T::default()))
                .collect(),
            capacity,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            pushing: AtomicBool::new(false),
            popping: AtomicBool::new(false),
        }
    }
}

impl<T: Copy> SpscRing<T> {
    /// Items between `head` and `tail`.
    fn distance(&self, head: usize, tail: usize) -> usize {
        if tail >= head {
            tail - head
        } else {
            tail + 2 * self.capacity - head
        }
    }

    fn slot(&self, index: usize) -> usize {
        if index >= self.capacity {
            index - self.capacity
        } else {
            index
        }
    }

    fn advance(&self, index: usize, n: usize) -> usize {
        let next = index + n; // < 4 * capacity, which the assert in new() keeps in range
        if next >= 2 * self.capacity {
            next - 2 * self.capacity
        } else {
            next
        }
    }

    /// Items currently queued. A snapshot: either side may move it right after.
    pub fn len(&self) -> usize {
        self.distance(
            self.head.load(Ordering::Acquire),
            self.tail.load(Ordering::Acquire),
        )
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Append as much of `src` as fits and return how many items were taken.
    /// What doesn't fit is dropped: the producer never waits.
    pub fn push(&self, src: &[T]) -> usize {
        if self.pushing.swap(true, Ordering::Acquire) {
            return 0; // another push is running; see the module docs
        }
        let tail = self.tail.load(Ordering::Relaxed); // only pushers store it
        let head = self.head.load(Ordering::Acquire); // slots the consumer freed
        let n = src.len().min(self.capacity - self.distance(head, tail));
        let start = self.slot(tail);
        let first = n.min(self.capacity - start);
        // SAFETY: `[start, start + first)` and `[0, n - first)` are inside the
        // buffer and inside the free region: n <= free space, so they don't
        // reach `head`, and the consumer won't read them until `tail` is
        // published below. The `pushing` flag makes this the only writer.
        // UnsafeCell<T> has T's layout, so the cells are a contiguous [T].
        unsafe {
            let base = UnsafeCell::raw_get(self.buf.as_ptr());
            std::ptr::copy_nonoverlapping(src.as_ptr(), base.add(start), first);
            std::ptr::copy_nonoverlapping(src.as_ptr().add(first), base, n - first);
        }
        self.tail.store(self.advance(tail, n), Ordering::Release);
        self.pushing.store(false, Ordering::Release);
        n
    }

    /// Move up to `dst.len()` queued items into `dst` and return how many.
    /// Any shortfall leaves the rest of `dst` untouched (the caller fills it).
    pub fn pop(&self, dst: &mut [T]) -> usize {
        if self.popping.swap(true, Ordering::Acquire) {
            return 0; // another pop is running; see the module docs
        }
        let head = self.head.load(Ordering::Relaxed); // only poppers store it
        let tail = self.tail.load(Ordering::Acquire); // what the producer published
        let n = dst.len().min(self.distance(head, tail));
        let start = self.slot(head);
        let first = n.min(self.capacity - start);
        // SAFETY: `[start, start + first)` and `[0, n - first)` are inside the
        // buffer and inside the published region (n <= queued), which the
        // producer finished writing before its Release of `tail` (Acquired
        // above) and won't touch again until `head` moves past it below. The
        // `popping` flag makes this the only reader.
        unsafe {
            let base = UnsafeCell::raw_get(self.buf.as_ptr()) as *const T;
            std::ptr::copy_nonoverlapping(base.add(start), dst.as_mut_ptr(), first);
            std::ptr::copy_nonoverlapping(base, dst.as_mut_ptr().add(first), n - first);
        }
        self.head.store(self.advance(head, n), Ordering::Release);
        self.popping.store(false, Ordering::Release);
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn push_pop_roundtrip() {
        let r = SpscRing::new(8);
        assert_eq!(r.push(&[1.0f32, 2.0, 3.0]), 3);
        let mut out = [0.0; 3];
        assert_eq!(r.pop(&mut out), 3);
        assert_eq!(out, [1.0, 2.0, 3.0]);
        assert_eq!(r.pop(&mut out), 0, "ring should be drained");
        assert!(r.is_empty());
    }

    #[test]
    fn push_drops_when_full() {
        let r = SpscRing::new(4);
        assert_eq!(r.push(&[1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0]), 4);
        assert_eq!(r.len(), 4);
        assert_eq!(r.push(&[7.0]), 0, "full: nothing more fits");
        let mut out = [0.0; 6];
        assert_eq!(r.pop(&mut out), 4);
        assert_eq!(&out[..4], &[1.0, 2.0, 3.0, 4.0], "the overflow was dropped");
    }

    #[test]
    fn pop_shortfall_reports_available() {
        let r = SpscRing::new(8);
        r.push(&[1.0f32, 2.0]);
        let mut out = [9.0; 4];
        assert_eq!(r.pop(&mut out), 2);
        assert_eq!(&out[..2], &[1.0, 2.0]);
        assert_eq!(&out[2..], &[9.0, 9.0]); // untouched
    }

    #[test]
    fn wraps_around() {
        let r = SpscRing::new(4);
        r.push(&[1.0f32, 2.0, 3.0]);
        let mut out = [0.0; 2];
        r.pop(&mut out); // head advances to 2
        assert_eq!(r.push(&[4.0, 5.0, 6.0]), 3); // wraps past capacity
        let mut all = [0.0; 4];
        assert_eq!(r.pop(&mut all), 4);
        assert_eq!(all, [3.0, 4.0, 5.0, 6.0]);
    }

    /// Every combination of fill level and position, laps past both the
    /// capacity and the `2 * capacity` index range, against a model queue.
    #[test]
    fn matches_a_model_queue_across_every_offset() {
        use std::collections::VecDeque;
        for cap in [1usize, 2, 3, 5, 8] {
            let r = SpscRing::new(cap);
            let mut model = VecDeque::new();
            let mut next = 0u32;
            for step in 0..400usize {
                let push_n = (step * 7 + cap) % (cap + 2);
                let src: Vec<u32> = (0..push_n as u32).map(|i| next + i).collect();
                let took = r.push(&src);
                assert_eq!(took, push_n.min(cap - model.len()), "cap {cap} step {step}");
                model.extend(&src[..took]);
                next += took as u32;
                assert_eq!(r.len(), model.len());

                let pop_n = (step * 5) % (cap + 2);
                let mut dst = vec![u32::MAX; pop_n];
                let got = r.pop(&mut dst);
                assert_eq!(got, pop_n.min(model.len()));
                for d in &dst[..got] {
                    assert_eq!(Some(*d), model.pop_front());
                }
                assert!(dst[got..].iter().all(|d| *d == u32::MAX));
            }
        }
    }

    /// Frames stay whole: the loopback queues [L, R] pairs, so a full ring
    /// can drop a frame but never split one and swap the channels after it.
    #[test]
    fn stereo_frames_cannot_split() {
        let r = SpscRing::new(3);
        assert_eq!(
            r.push(&[[1.0f32, -1.0], [2.0, -2.0], [3.0, -3.0], [4.0, -4.0]]),
            3
        );
        let mut out = [[0.0f32; 2]; 3];
        assert_eq!(r.pop(&mut out), 3);
        assert_eq!(out, [[1.0, -1.0], [2.0, -2.0], [3.0, -3.0]]);
    }

    /// A real producer and consumer on two threads, with uneven chunk sizes and
    /// each side outrunning the other at times. The producer retries what
    /// didn't fit, so every item must arrive exactly once and in sequence:
    /// any lost, duplicated, reordered or torn write shows up as a mismatch.
    #[test]
    fn two_thread_stress_delivers_every_item_in_sequence() {
        const TOTAL: u64 = 2_000_000;
        let r = Arc::new(SpscRing::<u64>::new(1021)); // odd: misaligns the wraps
        let producer = {
            let r = r.clone();
            std::thread::spawn(move || {
                let mut next = 0u64;
                let mut chunk = [0u64; 97];
                let mut size = 1usize;
                let mut refused = 0u64;
                while next < TOTAL {
                    size = size % 97 + 1;
                    let n = size.min((TOTAL - next) as usize);
                    for (i, c) in chunk[..n].iter_mut().enumerate() {
                        *c = next + i as u64;
                    }
                    let mut sent = 0;
                    while sent < n {
                        let took = r.push(&chunk[sent..n]);
                        if took == 0 {
                            refused += 1;
                            std::thread::yield_now();
                        }
                        sent += took;
                    }
                    next += n as u64;
                }
                refused
            })
        };
        let mut expected = 0u64;
        let mut buf = vec![0u64; 211];
        let mut size = 1usize;
        let mut empty_polls = 0u64;
        while expected < TOTAL {
            size = size % 211 + 1;
            let got = r.pop(&mut buf[..size]);
            for &v in &buf[..got] {
                assert_eq!(v, expected, "item out of sequence");
                expected += 1;
            }
            if got == 0 {
                empty_polls += 1;
                assert!(
                    !producer.is_finished() || !r.is_empty() || expected == TOTAL,
                    "producer finished but {} items never arrived",
                    TOTAL - expected
                );
                std::thread::yield_now();
            }
        }
        let refused = producer.join().unwrap();
        assert!(r.is_empty(), "nothing extra was queued");
        // Both edges were exercised: the ring ran full and ran dry.
        println!("ring stress: {refused} full pushes, {empty_polls} empty pops");
    }

    /// The lossy mode the tap uses: what doesn't fit is dropped, and the rest
    /// still arrives in order with nothing invented.
    #[test]
    fn two_thread_lossy_push_keeps_order_and_accounts_for_drops() {
        const TOTAL: u64 = 500_000;
        let r = Arc::new(SpscRing::<u64>::new(256));
        let producer = {
            let r = r.clone();
            std::thread::spawn(move || {
                let mut dropped = 0u64;
                let mut chunk = [0u64; 64];
                let mut next = 0u64;
                while next < TOTAL {
                    let n = 64.min((TOTAL - next) as usize);
                    for (i, c) in chunk[..n].iter_mut().enumerate() {
                        *c = next + i as u64;
                    }
                    dropped += (n - r.push(&chunk[..n])) as u64;
                    next += n as u64;
                }
                dropped
            })
        };
        let (mut received, mut last) = (0u64, None::<u64>);
        let mut buf = [0u64; 100];
        loop {
            let got = r.pop(&mut buf);
            for &v in &buf[..got] {
                assert!(v < TOTAL && last.is_none_or(|l| v > l), "bad item {v}");
                last = Some(v);
            }
            received += got as u64;
            if got == 0 {
                if producer.is_finished() && r.is_empty() {
                    break;
                }
                std::thread::yield_now();
            }
        }
        let dropped = producer.join().unwrap();
        assert_eq!(received + dropped, TOTAL);
    }

    /// The flags turn a second concurrent pusher away instead of letting two
    /// writers race. (The driver never does this; it must still be safe.)
    #[test]
    fn concurrent_pushers_never_corrupt_the_ring() {
        let r = Arc::new(SpscRing::<u32>::new(64));
        let pushers: Vec<_> = (0..4u32)
            .map(|id| {
                let r = r.clone();
                std::thread::spawn(move || {
                    for i in 0..20_000u32 {
                        r.push(&[id << 24 | i]);
                    }
                })
            })
            .collect();
        let mut seen_last = [None::<u32>; 4];
        let mut buf = [0u32; 16];
        while !pushers.iter().all(|p| p.is_finished()) || !r.is_empty() {
            let got = r.pop(&mut buf);
            for &v in &buf[..got] {
                let (id, seq) = ((v >> 24) as usize, v & 0xFF_FFFF);
                assert!(id < 4, "a torn or invented value: {v:#x}");
                assert!(
                    seen_last[id].is_none_or(|l| seq > l),
                    "pusher {id} reordered"
                );
                seen_last[id] = Some(seq);
            }
        }
        for p in pushers {
            p.join().unwrap();
        }
    }
}
