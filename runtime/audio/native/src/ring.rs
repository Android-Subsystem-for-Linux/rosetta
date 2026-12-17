//! Lock-free single-producer single-consumer ring of interleaved stereo `f32` frames.
//!
//! `Producer` writes directly into contiguous ring segments (no intermediate scratch copy) and
//! publishes completed batches with `Release` ordering; `Consumer` reads published segments with
//! `Acquire` ordering and releases consumed slots with `Release` ordering.

use std::{
    cell::UnsafeCell,
    slice,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

#[repr(align(64))]
struct Cursor(AtomicUsize);

struct Inner {
    frames: Box<[UnsafeCell<[f32; 2]>]>,
    written: Cursor,
    read: Cursor,
}

/// Sample formats directly readable from the stereo `f32` ring buffer.
pub(crate) trait Sample: Copy + Default + Send + Sync + 'static {
    fn copy_from_stereo(src: &[[f32; 2]], dst: &mut [(Self, Self)]);
}

impl Sample for f32 {
    fn copy_from_stereo(src: &[[f32; 2]], dst: &mut [(Self, Self)]) {
        for (out, &[left, right]) in dst.iter_mut().zip(src) {
            *out = (left, right);
        }
    }
}

impl Sample for i16 {
    fn copy_from_stereo(src: &[[f32; 2]], dst: &mut [(Self, Self)]) {
        for (out, &[left, right]) in dst.iter_mut().zip(src) {
            // Rust float-to-integer casts saturate at full scale.
            *out = (
                (left * 32768.0).round() as i16,
                (right * 32768.0).round() as i16,
            );
        }
    }
}

/// Exclusive producer half owned by the PA sink I/O thread.
pub(crate) struct Producer {
    inner: Arc<Inner>,
}

// SAFETY: `Producer` has sole write access to uncommitted ring slots `[written, read + capacity)`.
// Moving it across threads preserves the single-producer invariant (`!Sync`, `!Clone`).
unsafe impl Send for Producer {}

/// Exclusive consumer half owned by the real-time Oboe callback.
pub(crate) struct Consumer {
    inner: Arc<Inner>,
}

// SAFETY: `Consumer` has sole read access to committed ring slots `[read, written)`.
// Moving it across threads preserves the single-consumer invariant (`!Sync`, `!Clone`).
unsafe impl Send for Consumer {}

/// Lock-free read-only fill-level observer safe to share across threads.
#[derive(Clone)]
pub(crate) struct Observer {
    inner: Arc<Inner>,
}

// SAFETY: `Observer` only reads atomic cursors and never accesses `Inner::frames`.
unsafe impl Send for Observer {}
// SAFETY: `Observer` only reads atomic cursors and never accesses `Inner::frames`.
unsafe impl Sync for Observer {}

pub(crate) fn channel(capacity: usize) -> (Producer, Consumer, Observer) {
    assert!(
        capacity.is_power_of_two(),
        "ring capacity must be a non-zero power of two, got {capacity}"
    );
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Producer, Consumer, and Observer enforce SPSC slot ownership and atomic cursor synchronization across threads"
    )]
    let inner = Arc::new(Inner {
        frames: (0..capacity).map(|_| UnsafeCell::new([0.0, 0.0])).collect(),
        written: Cursor(AtomicUsize::new(0)),
        read: Cursor(AtomicUsize::new(0)),
    });
    (
        Producer {
            inner: Arc::clone(&inner),
        },
        Consumer {
            inner: Arc::clone(&inner),
        },
        Observer { inner },
    )
}

impl Producer {
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.inner.frames.len()
    }

    pub(crate) fn queued(&self) -> usize {
        let written = self.inner.written.0.load(Ordering::Relaxed);
        let read = self.inner.read.0.load(Ordering::Acquire);
        written.wrapping_sub(read)
    }

    /// Renders up to `max_frames` directly into 1 or 2 contiguous stereo `f32` ring segments.
    ///
    /// If `fill` panics, `written` is not advanced and partially written slots stay invisible to
    /// the consumer.
    pub(crate) fn write_with(
        &mut self,
        max_frames: usize,
        mut fill: impl FnMut(&mut [f32]),
    ) -> usize {
        let start = self.inner.written.0.load(Ordering::Relaxed);
        let read = self.inner.read.0.load(Ordering::Acquire);
        let capacity = self.inner.frames.len();
        let free = capacity.saturating_sub(start.wrapping_sub(read));
        let count = max_frames.min(free);
        if count == 0 {
            return 0;
        }

        let head = start & (capacity - 1);
        let first_len = count.min(capacity - head);
        let second_len = count - first_len;

        // SAFETY: `Producer` exclusively owns `[start, start + count)` until `written` is stored
        // with `Release`. Slicing `self.inner.frames[head..head + first_len]` first preserves
        // full-segment provenance across all `first_len` `UnsafeCell<[f32; 2]>` slots, which share
        // the exact layout and alignment of `[f32; 2]`.
        let first = unsafe {
            let seg = &self.inner.frames[head..head + first_len];
            slice::from_raw_parts_mut(seg.as_ptr().cast::<f32>().cast_mut(), first_len * 2)
        };
        fill(first);

        if second_len > 0 {
            // SAFETY: Same exclusive ownership and full-segment provenance for `[0..second_len]`,
            // which is disjoint from `[head..head + first_len]` because `count <= capacity`.
            let second = unsafe {
                let seg = &self.inner.frames[..second_len];
                slice::from_raw_parts_mut(seg.as_ptr().cast::<f32>().cast_mut(), second_len * 2)
            };
            fill(second);
        }

        self.inner
            .written
            .0
            .store(start.wrapping_add(count), Ordering::Release);
        count
    }
}

impl Consumer {
    /// Copies available frames into `output`, zero-fills any tail shortfall, and returns
    /// `(filled_frames, remaining_frames_after_read)`.
    pub(crate) fn read<T: Sample>(&mut self, output: &mut [(T, T)]) -> (usize, usize) {
        let start = self.inner.read.0.load(Ordering::Relaxed);
        let written = self.inner.written.0.load(Ordering::Acquire);
        let available = written.wrapping_sub(start);
        let count = available.min(output.len());
        let (filled, missing) = output.split_at_mut(count);

        if count > 0 {
            let capacity = self.inner.frames.len();
            let head = start & (capacity - 1);
            let first_len = count.min(capacity - head);
            let second_len = count - first_len;
            let (out_first, out_second) = filled.split_at_mut(first_len);

            // SAFETY: The `Acquire` load of `written` synchronizes with `Producer::write_with`'s
            // `Release` store. `Consumer` has exclusive read access to `[start, start + count)`
            // until `read` is stored with `Release`, and `seg` preserves full-segment provenance.
            let src_first = unsafe {
                let seg = &self.inner.frames[head..head + first_len];
                slice::from_raw_parts(seg.as_ptr().cast::<[f32; 2]>(), first_len)
            };
            T::copy_from_stereo(src_first, out_first);

            if second_len > 0 {
                // SAFETY: Same synchronization and full-segment provenance for `[0..second_len]`.
                let src_second = unsafe {
                    let seg = &self.inner.frames[..second_len];
                    slice::from_raw_parts(seg.as_ptr().cast::<[f32; 2]>(), second_len)
                };
                T::copy_from_stereo(src_second, out_second);
            }

            self.inner
                .read
                .0
                .store(start.wrapping_add(count), Ordering::Release);
        }

        missing.fill((T::default(), T::default()));
        (count, available - count)
    }
}

impl Observer {
    pub(crate) fn queued(&self) -> usize {
        // Read `read` before `written` so concurrent advancement can never underflow `wrapping_sub`.
        let read = self.inner.read.0.load(Ordering::Acquire);
        let written = self.inner.written.0.load(Ordering::Acquire);
        written.wrapping_sub(read).min(self.inner.frames.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    fn write_slice(producer: &mut Producer, samples: &[f32]) -> usize {
        let mut cursor = 0;
        producer.write_with(samples.len() / 2, |dst| {
            let end = cursor + dst.len();
            dst.copy_from_slice(&samples[cursor..end]);
            cursor = end;
        })
    }

    #[test]
    fn preserves_stereo_through_wrap_and_silences_the_tail() {
        let (mut producer, mut consumer, observer) = channel(4);
        assert_eq!(producer.capacity(), 4);
        assert_eq!(write_slice(&mut producer, &[1., -1., 2., -2., 3., -3.]), 3);
        assert_eq!(observer.queued(), 3);

        let mut first = [(0., 0.); 2];
        assert_eq!(consumer.read(&mut first), (2, 1));
        assert_eq!(first, [(1., -1.), (2., -2.)]);
        assert_eq!(observer.queued(), 1);

        // Wraps across indices [3] and [0] in two contiguous segments.
        let mut segments = Vec::new();
        let written = producer.write_with(2, |dst| {
            segments.push(dst.len());
            if segments.len() == 1 {
                dst.copy_from_slice(&[4., -4.]);
            } else {
                dst.copy_from_slice(&[5., -5.]);
            }
        });
        assert_eq!(written, 2);
        assert_eq!(segments, vec![2, 2]);
        assert_eq!(observer.queued(), 3);

        let mut rest = [(9., 9.); 4];
        assert_eq!(consumer.read(&mut rest), (3, 0));
        assert_eq!(rest, [(3., -3.), (4., -4.), (5., -5.), (0., 0.)]);
        assert_eq!(producer.queued(), 0);
        assert_eq!(observer.queued(), 0);
    }

    #[test]
    fn converts_and_saturates_i16_stereo_frames() {
        let (mut producer, mut consumer, _) = channel(4);
        assert_eq!(
            write_slice(&mut producer, &[0.0, 0.5, 2.0, -2.0, -0.25, 1.0]),
            3
        );
        let mut out = [(1i16, 1i16); 4];
        assert_eq!(consumer.read(&mut out), (3, 0));
        assert_eq!(
            out,
            [(0, 16384), (i16::MAX, i16::MIN), (-8192, i16::MAX), (0, 0)]
        );
    }

    #[test]
    fn write_clamps_to_remaining_free_capacity_without_overwriting_unread_frames() {
        let (mut producer, mut consumer, _) = channel(4);
        assert_eq!(write_slice(&mut producer, &[1., -1., 2., -2., 3., -3.]), 3);
        assert_eq!(write_slice(&mut producer, &[4., -4., 5., -5., 6., -6.]), 1);
        assert_eq!(producer.queued(), 4);
        assert_eq!(write_slice(&mut producer, &[7., -7.]), 0);

        let mut out = [(0., 0.); 4];
        assert_eq!(consumer.read(&mut out), (4, 0));
        assert_eq!(out, [(1., -1.), (2., -2.), (3., -3.), (4., -4.)]);
        assert_eq!(producer.queued(), 0);
    }

    #[test]
    fn concurrent_spsc_preserves_monotonic_sequence() {
        const TOTAL_FRAMES: usize = 200_000;
        let (mut producer, mut consumer, observer) = channel(256);

        let writer = thread::spawn(move || {
            let mut next = 0usize;
            while next < TOTAL_FRAMES {
                let batch = (TOTAL_FRAMES - next).min(37);
                let wrote = producer.write_with(batch, |dst| {
                    for frame in dst.as_chunks_mut::<2>().0 {
                        let val = next as f32;
                        frame[0] = val;
                        frame[1] = -val;
                        next += 1;
                    }
                });
                if wrote == 0 {
                    thread::yield_now();
                }
            }
        });

        let mut expected = 0usize;
        let mut buf = [(0.0f32, 0.0f32); 29];
        while expected < TOTAL_FRAMES {
            let need = (TOTAL_FRAMES - expected).min(buf.len());
            let (filled, _) = consumer.read(&mut buf[..need]);
            for &(left, right) in &buf[..filled] {
                let val = expected as f32;
                assert_eq!(left, val);
                assert_eq!(right, -val);
                expected += 1;
            }
            assert!(observer.queued() <= 256);
            if filled == 0 {
                thread::yield_now();
            }
        }

        writer.join().expect("producer thread panicked");
        assert_eq!(observer.queued(), 0);
    }

    #[test]
    #[should_panic(expected = "power of two")]
    fn rejects_zero_capacity() {
        let _ = channel(0);
    }

    #[test]
    #[should_panic(expected = "power of two")]
    fn rejects_non_power_of_two_capacity() {
        let _ = channel(3);
    }
}
