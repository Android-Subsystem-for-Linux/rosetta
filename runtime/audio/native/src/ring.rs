//! Stereo frames cross from a single PA producer to a single Oboe data callback.
//! Relaxed frame loads/stores compile to ordinary aligned loads/stores on arm64.
//! The release/acquire cursors publish complete batches and prevent early reuse.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[repr(align(64))]
struct Cursor(AtomicUsize);

pub(super) struct Ring {
    frames: Box<[AtomicU64]>,
    written: Cursor,
    read: Cursor,
}

impl Ring {
    pub(super) fn new(capacity: usize) -> Self {
        Self {
            frames: (0..capacity).map(|_| AtomicU64::new(0)).collect(),
            written: Cursor(AtomicUsize::new(0)),
            read: Cursor(AtomicUsize::new(0)),
        }
    }

    pub(super) fn capacity(&self) -> usize {
        self.frames.len()
    }

    // Only the producer queries fill level and writes. The consumer can only increase free space.
    pub(super) fn queued(&self) -> usize {
        self.written
            .0
            .load(Ordering::Relaxed)
            .wrapping_sub(self.read.0.load(Ordering::Acquire))
    }

    pub(super) fn write(&self, samples: &[f32]) {
        let start = self.written.0.load(Ordering::Relaxed);
        let mask = self.frames.len() - 1;
        for (offset, pair) in samples.as_chunks::<2>().0.iter().enumerate() {
            let bits = u64::from(pair[0].to_bits()) | (u64::from(pair[1].to_bits()) << 32);
            self.frames[start.wrapping_add(offset) & mask].store(bits, Ordering::Relaxed);
        }
        self.written
            .0
            .store(start.wrapping_add(samples.len() / 2), Ordering::Release);
    }

    pub(super) fn read<T: Copy + Default>(
        &self,
        output: &mut [(T, T)],
        convert: impl Fn(f32) -> T,
    ) -> usize {
        let start = self.read.0.load(Ordering::Relaxed);
        let available = self.written.0.load(Ordering::Acquire).wrapping_sub(start);
        let count = available.min(output.len());
        let mask = self.frames.len() - 1;
        let (filled, missing) = output.split_at_mut(count);
        for (offset, frame) in filled.iter_mut().enumerate() {
            let bits = self.frames[start.wrapping_add(offset) & mask].load(Ordering::Relaxed);
            *frame = (
                convert(f32::from_bits(bits as u32)),
                convert(f32::from_bits((bits >> 32) as u32)),
            );
        }
        self.read
            .0
            .store(start.wrapping_add(count), Ordering::Release);
        missing.fill((T::default(), T::default()));
        count
    }
}

#[cfg(test)]
mod tests {
    use super::Ring;

    #[test]
    fn preserves_stereo_through_wrap_and_silences_the_tail() {
        let ring = Ring::new(4);
        ring.write(&[1., -1., 2., -2., 3., -3.]);
        let mut first = [(0., 0.); 2];
        assert_eq!(ring.read(&mut first, |x| x), 2);
        assert_eq!(first, [(1., -1.), (2., -2.)]);
        ring.write(&[4., -4., 5., -5.]);
        let mut rest = [(9., 9.); 4];
        assert_eq!(ring.read(&mut rest, |x| x), 3);
        assert_eq!(rest, [(3., -3.), (4., -4.), (5., -5.), (0., 0.)]);
        assert_eq!(ring.queued(), 0);
    }
}
