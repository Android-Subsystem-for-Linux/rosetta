//! Lock-free single-producer single-consumer ring of mono `f32` capture frames.
//!
//! Uses two cache-line-aligned `AtomicU32` cursors (`written` and `read`) with `Acquire`/`Release`
//! ordering, zero CAS loops, no rewind, and no zero-filling on underrun:
//! - `Producer` (Oboe RT input callback) copies mono or downmixed multi-channel `f32`/`i16`
//!   frames into free slots, drops newest samples on overflow while counting overruns, and
//!   publishes `written` (`Release`).
//! - `Consumer` (`asl-source` I/O thread) reads available frames directly into a caller slice or
//!   skips excess oldest frames to bound latency, then publishes `read` (`Release`).

use std::{
    cell::UnsafeCell,
    slice,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

const I16_SCALE: f32 = 1.0 / 32768.0;

#[repr(align(64))]
struct Cursor32(AtomicU32);

struct Inner {
    frames: Box<[UnsafeCell<f32>]>,
    written: Cursor32,
    read: Cursor32,
    overruns: AtomicU64,
}

/// Exclusive producer half owned by the real-time Oboe input callback.
pub(crate) struct Producer {
    inner: Arc<Inner>,
}

// SAFETY: `Producer` has sole write access to uncommitted slots `[written, read + capacity)` and
// sole write access to `Inner::written`. Moving it across threads preserves SPSC ownership.
unsafe impl Send for Producer {}

/// Exclusive consumer half owned by the `asl-source` I/O thread.
pub(crate) struct Consumer {
    inner: Arc<Inner>,
}

// SAFETY: `Consumer` has sole read access to committed slots `[read, written)` and sole write
// access to `Inner::read`. Moving it across threads preserves SPSC ownership.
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
    channel_with_cursor(capacity, 0)
}

fn channel_with_cursor(capacity: usize, initial_cursor: u32) -> (Producer, Consumer, Observer) {
    assert!(
        capacity.is_power_of_two() && capacity <= (u32::MAX as usize) / 2,
        "capture ring capacity must be a non-zero power of two <= u32::MAX / 2, got {capacity}"
    );
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Producer, Consumer, and Observer enforce SPSC slot ownership and atomic cursor synchronization across threads"
    )]
    let inner = Arc::new(Inner {
        frames: (0..capacity).map(|_| UnsafeCell::new(0.0)).collect(),
        written: Cursor32(AtomicU32::new(initial_cursor)),
        read: Cursor32(AtomicU32::new(initial_cursor)),
        overruns: AtomicU64::new(0),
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

fn write_f32_downmix(src: &[f32], channels: usize, dst: &mut [f32]) {
    match channels {
        1 => dst.copy_from_slice(&src[..dst.len()]),
        2 => {
            for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
                *out = 0.5 * (frame[0] + frame[1]);
            }
        }
        _ => {
            let inv = 1.0 / channels as f32;
            for (out, frame) in dst.iter_mut().zip(src.chunks_exact(channels)) {
                *out = frame.iter().copied().sum::<f32>() * inv;
            }
        }
    }
}

fn write_i16_downmix(src: &[i16], channels: usize, dst: &mut [f32]) {
    match channels {
        1 => {
            for (out, &sample) in dst.iter_mut().zip(src) {
                *out = f32::from(sample) * I16_SCALE;
            }
        }
        2 => {
            let scale = 0.5 * I16_SCALE;
            for (out, frame) in dst.iter_mut().zip(src.as_chunks::<2>().0) {
                *out = (f32::from(frame[0]) + f32::from(frame[1])) * scale;
            }
        }
        _ => {
            let scale = I16_SCALE / channels as f32;
            for (out, frame) in dst.iter_mut().zip(src.chunks_exact(channels)) {
                let sum: f32 = frame.iter().map(|&sample| f32::from(sample)).sum();
                *out = sum * scale;
            }
        }
    }
}

impl Producer {
    /// Pushes interleaved `f32` capture samples (downmixing to mono when `channels > 1`),
    /// dropping newest frames on overflow. Returns `(written_frames, buffered_frames_after_push)`.
    pub(crate) fn push_f32(&mut self, interleaved: &[f32], channels: usize) -> (usize, usize) {
        self.push_interleaved(interleaved, channels, write_f32_downmix)
    }

    /// Pushes interleaved `i16` capture samples scaled by `1 / 32768` (downmixing to mono when
    /// `channels > 1`), dropping newest frames on overflow. Returns
    /// `(written_frames, buffered_frames_after_push)`.
    pub(crate) fn push_i16(&mut self, interleaved: &[i16], channels: usize) -> (usize, usize) {
        self.push_interleaved(interleaved, channels, write_i16_downmix)
    }

    fn push_interleaved<T>(
        &mut self,
        interleaved: &[T],
        channels: usize,
        mut fill: impl FnMut(&[T], usize, &mut [f32]),
    ) -> (usize, usize) {
        let write_pos = self.inner.written.0.load(Ordering::Relaxed);
        let read_pos = self.inner.read.0.load(Ordering::Acquire);
        let capacity = self.inner.frames.len();
        let occupied = write_pos.wrapping_sub(read_pos) as usize;
        if channels == 0 {
            return (0, occupied);
        }
        let total_frames = interleaved.len() / channels;
        if total_frames == 0 {
            return (0, occupied);
        }

        let free = capacity.saturating_sub(occupied);
        let count = total_frames.min(free);
        let dropped = total_frames - count;
        if dropped > 0 {
            self.inner
                .overruns
                .fetch_add(dropped as u64, Ordering::Relaxed);
        }
        if count == 0 {
            return (0, occupied);
        }

        let head = (write_pos as usize) & (capacity - 1);
        let first_len = count.min(capacity - head);
        let second_len = count - first_len;

        // SAFETY: `Producer` exclusively owns `[write_pos, write_pos + count)` because `read_pos`
        // was acquired after `Consumer` released those slots. Slicing `self.inner.frames` preserves
        // full-segment provenance across all `UnsafeCell<f32>` elements.
        let first = unsafe {
            let seg = &self.inner.frames[head..head + first_len];
            slice::from_raw_parts_mut(seg.as_ptr().cast::<f32>().cast_mut(), first_len)
        };
        let split_sample = first_len * channels;
        fill(&interleaved[..split_sample], channels, first);

        if second_len > 0 {
            // SAFETY: Disjoint wrap-around segment `[0..second_len]` within exclusive free range.
            let second = unsafe {
                let seg = &self.inner.frames[..second_len];
                slice::from_raw_parts_mut(seg.as_ptr().cast::<f32>().cast_mut(), second_len)
            };
            let end_sample = count * channels;
            fill(&interleaved[split_sample..end_sample], channels, second);
        }

        self.inner
            .written
            .0
            .store(write_pos.wrapping_add(count as u32), Ordering::Release);
        (count, occupied + count)
    }
}

impl Consumer {
    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.inner.frames.len()
    }

    #[cfg(test)]
    pub(crate) fn overruns(&self) -> u64 {
        self.inner.overruns.load(Ordering::Relaxed)
    }

    pub(crate) fn available(&self) -> usize {
        let written = self.inner.written.0.load(Ordering::Acquire);
        let read = self.inner.read.0.load(Ordering::Relaxed);
        written.wrapping_sub(read) as usize
    }

    /// Reads up to `dst.len()` available frames into `dst` without zero-filling any shortfall.
    pub(crate) fn read_into(&mut self, dst: &mut [f32]) -> usize {
        let written = self.inner.written.0.load(Ordering::Acquire);
        let read_pos = self.inner.read.0.load(Ordering::Relaxed);
        let avail = written.wrapping_sub(read_pos) as usize;
        let count = avail.min(dst.len());
        if count == 0 {
            return 0;
        }

        let capacity = self.inner.frames.len();
        let head = (read_pos as usize) & (capacity - 1);
        let first_len = count.min(capacity - head);
        let second_len = count - first_len;

        // SAFETY: `Acquire` on `written` synchronized with `Producer`'s `Release`, and `Producer`
        // cannot overwrite `[read_pos, read_pos + count)` until `read` advances below.
        let src_first = unsafe {
            let seg = &self.inner.frames[head..head + first_len];
            slice::from_raw_parts(seg.as_ptr().cast::<f32>(), first_len)
        };
        dst[..first_len].copy_from_slice(src_first);

        if second_len > 0 {
            // SAFETY: Same synchronization and provenance for `[0..second_len]`.
            let src_second = unsafe {
                let seg = &self.inner.frames[..second_len];
                slice::from_raw_parts(seg.as_ptr().cast::<f32>(), second_len)
            };
            dst[first_len..count].copy_from_slice(src_second);
        }

        self.inner
            .read
            .0
            .store(read_pos.wrapping_add(count as u32), Ordering::Release);
        count
    }

    /// Drops the oldest buffered frames so at most `max_buffered_frames` remain unread.
    pub(crate) fn skip_excess(&mut self, max_buffered_frames: usize) -> usize {
        let written = self.inner.written.0.load(Ordering::Acquire);
        let read_pos = self.inner.read.0.load(Ordering::Relaxed);
        let avail = written.wrapping_sub(read_pos) as usize;
        if avail <= max_buffered_frames {
            return 0;
        }
        let drop_count = avail - max_buffered_frames;
        self.inner
            .read
            .0
            .store(read_pos.wrapping_add(drop_count as u32), Ordering::Release);
        drop_count
    }
}

impl Observer {
    pub(crate) fn available(&self) -> usize {
        // Load `read` before `written` so `written` is never behind `read` even under concurrent
        // consumer progress; clamp to `capacity` in case producer advances between the two loads.
        let read = self.inner.read.0.load(Ordering::Acquire);
        let written = self.inner.written.0.load(Ordering::Acquire);
        (written.wrapping_sub(read) as usize).min(self.inner.frames.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
        thread,
    };

    #[test]
    fn preserves_mono_through_wrap_without_zero_filling_tail() {
        let (mut producer, mut consumer, observer) = channel(4);
        assert_eq!(consumer.capacity(), 4);

        assert_eq!(producer.push_f32(&[1.0, 2.0, 3.0], 1), (3, 3));
        assert_eq!(consumer.available(), 3);
        assert_eq!(observer.available(), 3);

        let mut head = [99.0; 2];
        assert_eq!(consumer.read_into(&mut head), 2);
        assert_eq!(head, [1.0, 2.0]);
        assert_eq!(consumer.available(), 1);

        // Wrap around indices [3] and [0], leaving unread tail untouched on read_into.
        assert_eq!(producer.push_f32(&[4.0, 5.0], 1), (2, 3));
        assert_eq!(observer.available(), 3);

        let mut rest = [77.0; 5];
        assert_eq!(consumer.read_into(&mut rest), 3);
        assert_eq!(rest, [3.0, 4.0, 5.0, 77.0, 77.0]);
        assert_eq!(consumer.available(), 0);
        assert_eq!(observer.available(), 0);
        assert_eq!(consumer.overruns(), 0);
    }

    #[test]
    fn converts_i16_to_f32_accurately() {
        let (mut producer, mut consumer, _) = channel(8);
        let samples = [i16::MIN, -16384, -8192, 0, 16384, i16::MAX];
        assert_eq!(producer.push_i16(&samples, 1), (6, 6));

        let mut out = [0.0; 6];
        assert_eq!(consumer.read_into(&mut out), 6);
        assert_eq!(out[0], -1.0);
        assert_eq!(out[1], -0.5);
        assert_eq!(out[2], -0.25);
        assert_eq!(out[3], 0.0);
        assert_eq!(out[4], 0.5);
        assert!((out[5] - (32767.0 / 32768.0)).abs() < 1e-7);
    }

    #[test]
    fn downmixes_stereo_and_multichannel_for_f32_and_i16() {
        let (mut producer, mut consumer, _) = channel(8);

        // Stereo f32 -> mono average.
        assert_eq!(producer.push_f32(&[1.0, -1.0, 0.25, 0.75], 2), (2, 2));
        // 4-channel f32 -> mono average, ignoring trailing incomplete sample.
        assert_eq!(producer.push_f32(&[0.2, 0.4, 0.6, 0.8, 9.0], 4), (1, 3));
        // Zero channels safely ignored.
        assert_eq!(producer.push_f32(&[1.0, 2.0], 0), (0, 3));

        // Stereo i16 -> mono average without overflow on full-scale extremes.
        assert_eq!(
            producer.push_i16(&[i16::MIN, i16::MIN, 16384, 0], 2),
            (2, 5)
        );
        // 4-channel i16 -> mono average.
        assert_eq!(producer.push_i16(&[16384, 16384, 0, 0], 4), (1, 6));

        let mut out = [0.0; 6];
        assert_eq!(consumer.read_into(&mut out), 6);
        assert!((out[0] - 0.0).abs() < 1e-6);
        assert!((out[1] - 0.5).abs() < 1e-6);
        assert!((out[2] - 0.5).abs() < 1e-6);
        assert!((out[3] - (-1.0)).abs() < 1e-6);
        assert!((out[4] - 0.25).abs() < 1e-6);
        assert!((out[5] - 0.25).abs() < 1e-6);
    }

    #[test]
    fn overflow_drops_newest_and_counts_overruns() {
        let (mut producer, mut consumer, _) = channel(4);
        assert_eq!(producer.push_f32(&[1.0, 2.0, 3.0], 1), (3, 3));
        assert_eq!(producer.push_f32(&[4.0, 5.0, 6.0], 1), (1, 4));
        assert_eq!(consumer.overruns(), 2);

        // Fully full ring drops entire incoming burst cleanly.
        assert_eq!(producer.push_f32(&[7.0, 8.0], 1), (0, 4));
        assert_eq!(consumer.overruns(), 4);

        let mut out = [0.0; 4];
        assert_eq!(consumer.read_into(&mut out), 4);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn skip_excess_drops_oldest_and_bounds_latency() {
        let (mut producer, mut consumer, observer) = channel(8);
        assert_eq!(
            producer.push_f32(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 1),
            (6, 6)
        );

        // No-op when buffered <= cap.
        assert_eq!(consumer.skip_excess(6), 0);
        assert_eq!(consumer.skip_excess(8), 0);

        // Retain newest 2 frames.
        assert_eq!(consumer.skip_excess(2), 4);
        assert_eq!(consumer.available(), 2);
        assert_eq!(observer.available(), 2);

        let mut out = [0.0; 2];
        assert_eq!(consumer.read_into(&mut out), 2);
        assert_eq!(out, [5.0, 6.0]);

        // skip_excess(0) empties everything.
        assert_eq!(producer.push_f32(&[7.0, 8.0, 9.0], 1), (3, 3));
        assert_eq!(consumer.skip_excess(0), 3);
        assert_eq!(consumer.available(), 0);
    }

    #[test]
    fn handles_u32_cursor_wraparound() {
        let (mut producer, mut consumer, observer) = channel_with_cursor(8, u32::MAX - 2);
        assert_eq!(
            producer.push_f32(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 1),
            (6, 6)
        );
        assert_eq!(consumer.available(), 6);
        assert_eq!(observer.available(), 6);

        assert_eq!(consumer.skip_excess(4), 2);
        let mut out = [0.0; 4];
        assert_eq!(consumer.read_into(&mut out), 4);
        assert_eq!(out, [3.0, 4.0, 5.0, 6.0]);
        assert_eq!(consumer.available(), 0);
    }

    #[test]
    fn concurrent_spsc_and_observer_stay_consistent() {
        const CAPACITY: usize = 256;
        const TARGET_FRAMES: usize = 200_000;

        let (mut producer, mut consumer, observer) = channel(CAPACITY);
        let done = Arc::new(AtomicBool::new(false));
        let done_obs = Arc::clone(&done);

        let watcher = thread::spawn(move || {
            let mut ticks = 0usize;
            while !done_obs.load(AtomicOrdering::Acquire) {
                let avail = observer.available();
                assert!(avail <= CAPACITY, "observer reported {avail} > {CAPACITY}");
                ticks += 1;
                if ticks.is_multiple_of(64) {
                    thread::yield_now();
                }
            }
            assert!(observer.available() <= CAPACITY);
        });

        let writer = thread::spawn(move || {
            let mut next = 0usize;
            let mut dropped = 0u64;
            let mut batch = [0.0f32; 48];
            while next < TARGET_FRAMES {
                let len = ((next % 37) + 1).min(batch.len()).min(TARGET_FRAMES - next);
                for (i, slot) in batch[..len].iter_mut().enumerate() {
                    *slot = (next + i) as f32;
                }
                let (wrote, _) = producer.push_f32(&batch[..len], 1);
                dropped += (len - wrote) as u64;
                next += wrote;
                if wrote == 0 {
                    thread::yield_now();
                }
            }
            dropped
        });

        let mut expected = 0usize;
        let mut buf = [0.0f32; 64];
        while expected < TARGET_FRAMES {
            let want = ((expected % 53) + 1).min(buf.len());
            let read = consumer.read_into(&mut buf[..want]);
            for &sample in &buf[..read] {
                assert_eq!(sample, expected as f32, "discontinuity at frame {expected}");
                expected += 1;
            }
            if read == 0 {
                thread::yield_now();
            }
        }

        done.store(true, AtomicOrdering::Release);
        let expected_overruns = writer.join().expect("producer thread panicked");
        watcher.join().expect("observer thread panicked");
        assert_eq!(consumer.overruns(), expected_overruns);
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
