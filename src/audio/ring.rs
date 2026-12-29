//! A bounded queue of samples between one writer (the decoding worker) and
//! one reader (the device callback). Neither side can make the other wait.
//!
//! The samples are atomics only so that this needs no unsafe code. Relaxed
//! 32-bit loads and stores are ordinary moves on every supported CPU.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

pub(super) struct Ring {
    samples: Box<[AtomicU32]>,
    // Running totals, not indices. Their difference is the fill level, so a
    // full and an empty ring stay distinct. The power-of-two capacity keeps
    // positions valid even if a 32-bit total wraps.
    written: AtomicUsize,
    read: AtomicUsize,
}

impl Ring {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            samples: (0..capacity.next_power_of_two())
                .map(|_| AtomicU32::new(0))
                .collect(),
            written: AtomicUsize::new(0),
            read: AtomicUsize::new(0),
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.samples.len()
    }

    pub(super) fn len(&self) -> usize {
        // Read first. The other order could see a newer read total than the
        // write total it belongs to when a third thread asks for the level.
        let read = self.read.load(Ordering::Acquire);
        let written = self.written.load(Ordering::Acquire);
        written.wrapping_sub(read).min(self.capacity())
    }

    fn slot(&self, position: usize) -> &AtomicU32 {
        &self.samples[position & (self.capacity() - 1)]
    }

    /// Writer only. Append all samples or, when they do not fit, none.
    pub(super) fn push(&self, samples: &[f32]) -> bool {
        // Acquire pairs with `skip`, so the reader is done with the slots
        // it released before they are overwritten.
        if samples.len() > self.capacity() - self.len() {
            return false;
        }
        let start = self.written.load(Ordering::Relaxed);
        for (i, sample) in samples.iter().enumerate() {
            self.slot(start.wrapping_add(i))
                .store(sample.to_bits(), Ordering::Relaxed);
        }
        // Release publishes the stores above to a reader that acquires this
        // total in `len`.
        self.written
            .store(start.wrapping_add(samples.len()), Ordering::Release);
        true
    }

    /// Reader only. Copy the oldest samples and leave them queued. The
    /// caller asks for at most `len` samples.
    pub(super) fn peek(&self, out: &mut [f32]) {
        debug_assert!(out.len() <= self.len());
        let start = self.read.load(Ordering::Relaxed);
        for (i, sample) in out.iter_mut().enumerate() {
            *sample = f32::from_bits(self.slot(start.wrapping_add(i)).load(Ordering::Relaxed));
        }
    }

    /// Reader only. Release the oldest samples, or all if there are fewer.
    /// Overtaking the writer would make the ring look full for good.
    pub(super) fn skip(&self, count: usize) {
        let count = count.min(self.len());
        let read = self.read.load(Ordering::Relaxed);
        self.read.store(read.wrapping_add(count), Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_leave_in_order_across_the_wrap_and_a_full_ring_refuses_whole_packets() {
        let ring = Ring::new(7);
        assert_eq!(ring.capacity(), 8);
        let mut next = 0.;
        let mut expected = 0.;
        for _ in 0..50 {
            let packet: [f32; 3] = std::array::from_fn(|i| next + i as f32);
            assert!(ring.push(&packet) && ring.push(&packet.map(|v| v + 3.)));
            next += 6.;
            assert!(!ring.push(&packet), "two samples of space for three");
            assert_eq!(ring.len(), 6);
            let mut out = [0.; 6];
            ring.peek(&mut out);
            assert_eq!(out, std::array::from_fn(|i| expected + i as f32));
            assert_eq!(ring.len(), 6, "peeking does not consume");
            ring.skip(6);
            expected += 6.;
        }
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn releasing_more_than_there_is_only_empties_the_ring() {
        let ring = Ring::new(8);
        ring.push(&[1.; 3]);
        ring.skip(5);
        assert_eq!(ring.len(), 0);
        assert!(ring.push(&[2.; 8]));
        let mut out = [0.; 8];
        ring.peek(&mut out);
        assert_eq!(out, [2.; 8]);
    }

    #[test]
    fn concurrent_reads_never_see_missing_repeated_or_reordered_samples() {
        const TOTAL: usize = 1 << 20;
        let ring = Ring::new(1 << 10);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let mut sent = 0;
                while sent < TOTAL {
                    // Integers below 2^24 are exact in f32.
                    let packet: [f32; 64] = std::array::from_fn(|i| (sent + i) as f32);
                    if ring.push(&packet) {
                        sent += packet.len();
                    } else {
                        std::thread::yield_now();
                    }
                }
            });
            let mut out = [0.; 97];
            let mut seen = 0;
            while seen < TOTAL {
                let n = ring.len().min(out.len());
                ring.peek(&mut out[..n]);
                ring.skip(n);
                for (i, sample) in out[..n].iter().enumerate() {
                    assert_eq!(*sample, (seen + i) as f32);
                }
                seen += n;
                if n == 0 {
                    std::thread::yield_now();
                }
            }
        });
    }
}
