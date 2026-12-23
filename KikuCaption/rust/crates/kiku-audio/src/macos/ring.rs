//! A fixed-size single-producer/single-consumer ring of `f32` samples. The producer (a Core Audio
//! IOProc on the real-time thread) never allocates, locks or blocks: when the ring is full the
//! newest samples are dropped and counted.

use std::cell::UnsafeCell;
use std::sync::atomic::{AtomicUsize, Ordering};

pub(crate) struct Ring {
    buf: Box<[UnsafeCell<f32>]>,
    mask: usize,
    /// Total samples written (only the producer stores it).
    head: AtomicUsize,
    /// Total samples read (only the consumer stores it).
    tail: AtomicUsize,
    dropped: AtomicUsize,
}

// SAFETY: slots are only written by the single producer in the free region `[head, tail + cap)`
// and only read by the single consumer in the filled region `[tail, head)`. The regions are
// handed over with Release stores / Acquire loads of `head` and `tail`, so no slot is accessed by
// both sides at once. Callers uphold "one producer thread, one consumer thread".
unsafe impl Sync for Ring {}
unsafe impl Send for Ring {}

impl Ring {
    /// `min_capacity` is rounded up to a power of two.
    pub fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(2).next_power_of_two();
        Self {
            buf: (0..cap).map(|_| UnsafeCell::new(0.0)).collect(),
            mask: cap - 1,
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            dropped: AtomicUsize::new(0),
        }
    }

    pub fn capacity(&self) -> usize {
        self.mask + 1
    }

    /// Producer side. Writes up to `n` samples produced by `sample(i)`; returns how many fit.
    pub fn push_with(&self, n: usize, mut sample: impl FnMut(usize) -> f32) -> usize {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        let free = self.capacity() - head.wrapping_sub(tail);
        let take = n.min(free);
        for i in 0..take {
            // SAFETY: slot `head + i` is in the free region owned by the producer (see `Sync`).
            unsafe { *self.buf[(head.wrapping_add(i)) & self.mask].get() = sample(i) };
        }
        self.head.store(head.wrapping_add(take), Ordering::Release);
        if take < n {
            self.dropped.fetch_add(n - take, Ordering::Relaxed);
        }
        take
    }

    /// Consumer side. Appends everything available to `out`.
    pub fn pop_into(&self, out: &mut Vec<f32>) -> usize {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        let n = head.wrapping_sub(tail);
        out.reserve(n);
        for i in 0..n {
            // SAFETY: slot `tail + i` is in the filled region owned by the consumer.
            out.push(unsafe { *self.buf[(tail.wrapping_add(i)) & self.mask].get() });
        }
        self.tail.store(tail.wrapping_add(n), Ordering::Release);
        n
    }

    /// Samples dropped because the consumer fell behind (since the last call).
    pub fn take_dropped(&self) -> usize {
        self.dropped.swap(0, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn fills_drains_and_counts_overflow() {
        let r = Ring::new(5);
        assert_eq!(r.capacity(), 8);
        assert_eq!(r.push_with(6, |i| i as f32), 6);
        let mut out = Vec::new();
        assert_eq!(r.pop_into(&mut out), 6);
        assert_eq!(out, [0.0, 1.0, 2.0, 3.0, 4.0, 5.0]);
        // Wraps around the end of the buffer.
        assert_eq!(r.push_with(10, |i| 10.0 + i as f32), 8);
        assert_eq!(r.take_dropped(), 2);
        assert_eq!(r.take_dropped(), 0);
        out.clear();
        r.pop_into(&mut out);
        assert_eq!(out, (10..18).map(|v| v as f32).collect::<Vec<_>>());
    }

    #[test]
    fn one_producer_one_consumer_keep_order() {
        let r = Arc::new(Ring::new(256));
        let p = r.clone();
        let producer = std::thread::spawn(move || {
            let mut next = 0usize;
            while next < 100_000 {
                let n = p.push_with(37.min(100_000 - next), |i| (next + i) as f32);
                next += n;
                if n == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut got = Vec::new();
        while got.len() < 100_000 {
            if r.pop_into(&mut got) == 0 {
                std::thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert!(got.iter().enumerate().all(|(i, &v)| v == i as f32));
    }
}
