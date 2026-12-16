//! A fixed-size ring of the most recent microphone samples, so the first syllable spoken just
//! before the hotkey registers is not lost.

/// Keeps the last `capacity` samples.
#[derive(Debug, Clone)]
pub struct PreRoll {
    buf: Vec<i16>,
    /// Next write position.
    head: usize,
    /// Valid samples (≤ capacity).
    len: usize,
}

impl PreRoll {
    pub fn new(capacity: usize) -> Self {
        Self { buf: vec![0; capacity], head: 0, len: 0 }
    }

    /// `ms` of audio at `rate` Hz.
    pub fn with_duration(ms: u32, rate: u32) -> Self {
        Self::new((ms as usize * rate as usize) / 1000)
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, samples: &[i16]) {
        let cap = self.buf.len();
        if cap == 0 {
            return;
        }
        // Only the tail can survive.
        let samples = if samples.len() > cap { &samples[samples.len() - cap..] } else { samples };
        let first = samples.len().min(cap - self.head);
        self.buf[self.head..self.head + first].copy_from_slice(&samples[..first]);
        let rest = samples.len() - first;
        self.buf[..rest].copy_from_slice(&samples[first..]);
        self.head = (self.head + samples.len()) % cap;
        self.len = (self.len + samples.len()).min(cap);
    }

    /// The buffered samples, oldest first.
    pub fn snapshot(&self) -> Vec<i16> {
        let cap = self.buf.len();
        let mut out = Vec::with_capacity(self.len);
        if self.len == 0 {
            return out;
        }
        let start = (self.head + cap - self.len) % cap;
        if start + self.len <= cap {
            out.extend_from_slice(&self.buf[start..start + self.len]);
        } else {
            out.extend_from_slice(&self.buf[start..]);
            out.extend_from_slice(&self.buf[..self.head]);
        }
        out
    }

    /// The buffered samples, oldest first, leaving the ring empty.
    pub fn take(&mut self) -> Vec<i16> {
        let out = self.snapshot();
        self.clear();
        out
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_most_recent_samples_in_order() {
        let mut p = PreRoll::new(5);
        assert!(p.snapshot().is_empty());
        p.push(&[1, 2]);
        assert_eq!(p.snapshot(), vec![1, 2]);
        p.push(&[3, 4, 5]);
        assert_eq!(p.snapshot(), vec![1, 2, 3, 4, 5]);
        p.push(&[6, 7]);
        assert_eq!(p.snapshot(), vec![3, 4, 5, 6, 7]);
        p.push(&[8]);
        assert_eq!(p.snapshot(), vec![4, 5, 6, 7, 8]);
        assert_eq!(p.len(), 5);
    }

    #[test]
    fn a_push_longer_than_capacity_keeps_its_tail() {
        let mut p = PreRoll::new(3);
        p.push(&[1]);
        p.push(&[2, 3, 4, 5, 6, 7]);
        assert_eq!(p.snapshot(), vec![5, 6, 7]);
        assert_eq!(p.take(), vec![5, 6, 7]);
        assert!(p.is_empty());
        p.push(&[9]);
        assert_eq!(p.snapshot(), vec![9]);
    }

    #[test]
    fn duration_and_zero_capacity() {
        assert_eq!(PreRoll::with_duration(300, 16_000).capacity(), 4800);
        let mut p = PreRoll::with_duration(0, 16_000);
        p.push(&[1, 2, 3]);
        assert!(p.snapshot().is_empty());
    }

    #[test]
    fn wraps_many_times() {
        let mut p = PreRoll::new(7);
        let all: Vec<i16> = (0..100).collect();
        for chunk in all.chunks(3) {
            p.push(chunk);
        }
        assert_eq!(p.snapshot(), (93..100).collect::<Vec<i16>>());
    }
}
