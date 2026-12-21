//! Lock-free single-producer single-consumer ring of interleaved stereo `f32` frames with
//! lock-free producer rewind.
//!
//! `state` packs `(written: u32, read_end: u32)` into one `AtomicU64` while `read_done` tracks
//! slots released after the consumer finishes copying them out, maintaining the invariant
//! `read_done <= read_end <= written <= read_done + capacity` (mod 2^32) at all times.
//!
//! - `Producer::write_with` writes directly into uncommitted slots `[written, read_done + capacity)`
//!   and publishes with a single high-32-bit `fetch_add(..., Release)`.
//! - `Consumer::read` atomically claims `[read_end, read_end + count)` via CAS on `state`
//!   (`AcqRel`), copies without blocking, and releases the claimed slots via `read_done` (`Release`).
//! - `Producer::rewind` atomically pulls `written` back via CAS on `state` (`AcqRel`) while
//!   strictly preserving `written >= read_end + guard_frames`.

use std::{
    cell::UnsafeCell,
    slice,
    sync::{
        Arc,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
};

#[repr(align(64))]
struct Cursor64(AtomicU64);

#[repr(align(64))]
struct Cursor32(AtomicU32);

struct Inner {
    frames: Box<[UnsafeCell<[f32; 2]>]>,
    state: Cursor64,
    read_done: Cursor32,
}

#[inline]
const fn pack(written: u32, read_end: u32) -> u64 {
    ((written as u64) << 32) | (read_end as u64)
}

#[inline]
const fn unpack(state: u64) -> (u32, u32) {
    ((state >> 32) as u32, state as u32)
}

/// Sample formats directly readable from the stereo `f32` ring buffer.
pub(crate) trait Sample: Copy + Default + Send + Sync + 'static {
    fn copy_from_stereo(src: &[[f32; 2]], dst: &mut [[Self; 2]]);
    fn copy_mono_from_stereo(src: &[[f32; 2]], dst: &mut [Self]);
}

impl Sample for f32 {
    fn copy_from_stereo(src: &[[f32; 2]], dst: &mut [[Self; 2]]) {
        dst.copy_from_slice(src);
    }

    fn copy_mono_from_stereo(src: &[[f32; 2]], dst: &mut [Self]) {
        for (out, &[left, right]) in dst.iter_mut().zip(src) {
            *out = (left + right) * 0.5;
        }
    }
}

impl Sample for i16 {
    fn copy_from_stereo(src: &[[f32; 2]], dst: &mut [[Self; 2]]) {
        for (out, &[left, right]) in dst.iter_mut().zip(src) {
            // Rust float-to-integer casts saturate at full scale.
            *out = [
                (left * 32768.0).round() as i16,
                (right * 32768.0).round() as i16,
            ];
        }
    }

    fn copy_mono_from_stereo(src: &[[f32; 2]], dst: &mut [Self]) {
        for (out, &[left, right]) in dst.iter_mut().zip(src) {
            *out = (((left + right) * 0.5) * 32768.0).round() as i16;
        }
    }
}

/// Exclusive producer half owned by the PA sink I/O thread.
pub(crate) struct Producer {
    inner: Arc<Inner>,
}

// SAFETY: `Producer` has sole write access to uncommitted ring slots `[written, read_done + capacity)`.
// Moving it across threads preserves the single-producer invariant (`!Sync`, `!Clone`).
unsafe impl Send for Producer {}

/// Exclusive consumer half owned by the real-time Oboe callback.
pub(crate) struct Consumer {
    inner: Arc<Inner>,
}

// SAFETY: `Consumer` has sole read access to claimed ring slots `[read_done, read_end)`.
// Moving it across threads preserves the single-consumer invariant (`!Sync`, `!Clone`).
unsafe impl Send for Consumer {}

/// Lock-free read-only fill-level observer safe to share across threads.
#[derive(Clone)]
pub(crate) struct Observer {
    inner: Arc<Inner>,
}

// SAFETY: `Observer` only reads `Inner::state` atomically and never accesses `Inner::frames`.
unsafe impl Send for Observer {}
// SAFETY: `Observer` only reads `Inner::state` atomically and never accesses `Inner::frames`.
unsafe impl Sync for Observer {}

pub(crate) fn channel(capacity: usize) -> (Producer, Consumer, Observer) {
    channel_with_cursor(capacity, 0)
}

fn channel_with_cursor(capacity: usize, initial_cursor: u32) -> (Producer, Consumer, Observer) {
    assert!(
        capacity.is_power_of_two() && capacity <= (u32::MAX as usize) / 2,
        "ring capacity must be a non-zero power of two <= u32::MAX / 2, got {capacity}"
    );
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "Producer, Consumer, and Observer enforce SPSC slot ownership and atomic cursor synchronization across threads"
    )]
    let inner = Arc::new(Inner {
        frames: (0..capacity).map(|_| UnsafeCell::new([0.0, 0.0])).collect(),
        state: Cursor64(AtomicU64::new(pack(initial_cursor, initial_cursor))),
        read_done: Cursor32(AtomicU32::new(initial_cursor)),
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
        let (written, read_end) = unpack(self.inner.state.0.load(Ordering::Acquire));
        written.wrapping_sub(read_end) as usize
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
        let (start, _) = unpack(self.inner.state.0.load(Ordering::Relaxed));
        let read_done = self.inner.read_done.0.load(Ordering::Acquire);
        let capacity = self.inner.frames.len();
        let occupied = start.wrapping_sub(read_done) as usize;
        let free = capacity.saturating_sub(occupied);
        let count = max_frames.min(free);
        if count == 0 {
            return 0;
        }

        let head = (start as usize) & (capacity - 1);
        let first_len = count.min(capacity - head);
        let second_len = count - first_len;

        // SAFETY: `Producer` exclusively owns `[start, start + count)` because `read_done` was
        // acquired after `Consumer` finished reading the previous lap and `written` only advances
        // below on `Producer`. Slicing `self.inner.frames[head..head + first_len]` preserves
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

        // Low 32 bits are zero, so the high 32-bit `written` cursor wraps independently without
        // disturbing concurrent `read_end` updates from `Consumer::read`.
        self.inner
            .state
            .0
            .fetch_add((count as u64) << 32, Ordering::Release);
        count
    }

    /// Rewinds up to `max_frames` uncommitted-to-hardware frames while preserving at least
    /// `guard_frames` ahead of the consumer's claimed `read_end`.
    #[cfg(any(test, feature = "pulse-server"))]
    pub(crate) fn rewind(&mut self, max_frames: usize, guard_frames: usize) -> usize {
        if max_frames == 0 {
            return 0;
        }
        let mut cur = self.inner.state.0.load(Ordering::Acquire);
        loop {
            let (written, read_end) = unpack(cur);
            let queued = written.wrapping_sub(read_end) as usize;
            let want = max_frames.min(queued.saturating_sub(guard_frames));
            if want == 0 {
                return 0;
            }
            let next = pack(written.wrapping_sub(want as u32), read_end);
            match self.inner.state.0.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return want,
                Err(observed) => cur = observed,
            }
        }
    }
}

impl Consumer {
    /// Copies available frames into `output`, zero-fills any tail shortfall, and returns
    /// `(filled_frames, remaining_frames_after_read)`.
    pub(crate) fn read<T: Sample>(&mut self, output: &mut [[T; 2]]) -> (usize, usize) {
        let Some((start, count, remaining)) = self.claim_frames(output.len()) else {
            output.fill([T::default(); 2]);
            return (0, 0);
        };
        let (filled, missing) = output.split_at_mut(count);
        self.copy_claimed(start, count, |src, offset| {
            let len = src.len();
            T::copy_from_stereo(src, &mut filled[offset..offset + len]);
        });
        missing.fill([T::default(); 2]);
        (count, remaining)
    }

    /// Reads interleaved output samples for `channels` (stereo passthrough or mono downmix),
    /// returning `Some((total_frames, filled_frames, remaining_frames))` or `None` after
    /// zero-filling `output` when `channels` is unsupported or `output.len()` is misaligned.
    pub(crate) fn read_interleaved<T: Sample>(
        &mut self,
        output: &mut [T],
        channels: usize,
    ) -> Option<(usize, usize, usize)> {
        match channels {
            2 if output.len().is_multiple_of(2) => {
                let stereo = output.as_chunks_mut::<2>().0;
                let total = stereo.len();
                let (filled, remaining) = self.read(stereo);
                Some((total, filled, remaining))
            }
            1 => {
                let total = output.len();
                let (filled, remaining) = self.read_mono(output);
                Some((total, filled, remaining))
            }
            _ => {
                output.fill(T::default());
                None
            }
        }
    }

    fn read_mono<T: Sample>(&mut self, output: &mut [T]) -> (usize, usize) {
        let Some((start, count, remaining)) = self.claim_frames(output.len()) else {
            output.fill(T::default());
            return (0, 0);
        };
        let (filled, missing) = output.split_at_mut(count);
        self.copy_claimed(start, count, |src, offset| {
            let len = src.len();
            T::copy_mono_from_stereo(src, &mut filled[offset..offset + len]);
        });
        missing.fill(T::default());
        (count, remaining)
    }

    fn claim_frames(&mut self, max_frames: usize) -> Option<(u32, usize, usize)> {
        let mut cur = self.inner.state.0.load(Ordering::Acquire);
        loop {
            let (written, read_end) = unpack(cur);
            let available = written.wrapping_sub(read_end) as usize;
            let count = available.min(max_frames);
            if count == 0 {
                return None;
            }
            let next = pack(written, read_end.wrapping_add(count as u32));
            match self.inner.state.0.compare_exchange_weak(
                cur,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some((read_end, count, available - count)),
                Err(observed) => cur = observed,
            }
        }
    }

    fn copy_claimed(&mut self, start: u32, count: usize, mut copy: impl FnMut(&[[f32; 2]], usize)) {
        let capacity = self.inner.frames.len();
        let head = (start as usize) & (capacity - 1);
        let first_len = count.min(capacity - head);
        let second_len = count - first_len;

        // SAFETY: The `AcqRel` CAS synchronized with `Producer::write_with`'s `Release` and
        // advanced `read_end` past `[start, start + count)`, so `Producer::rewind` cannot retreat
        // into this range and `Producer::write_with` cannot overwrite it until `read_done` advances.
        let src_first = unsafe {
            let seg = &self.inner.frames[head..head + first_len];
            slice::from_raw_parts(seg.as_ptr().cast::<[f32; 2]>(), first_len)
        };
        copy(src_first, 0);

        if second_len > 0 {
            // SAFETY: Same synchronization and full-segment provenance for `[0..second_len]`.
            let src_second = unsafe {
                let seg = &self.inner.frames[..second_len];
                slice::from_raw_parts(seg.as_ptr().cast::<[f32; 2]>(), second_len)
            };
            copy(src_second, first_len);
        }

        self.inner
            .read_done
            .0
            .store(start.wrapping_add(count as u32), Ordering::Release);
    }
}

impl Observer {
    pub(crate) fn queued(&self) -> usize {
        let (written, read_end) = unpack(self.inner.state.0.load(Ordering::Acquire));
        written.wrapping_sub(read_end) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::atomic::{AtomicBool, Ordering as AtomicOrdering},
        thread,
    };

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

        let mut first = [[0., 0.]; 2];
        assert_eq!(consumer.read(&mut first), (2, 1));
        assert_eq!(first, [[1., -1.], [2., -2.]]);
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

        let mut rest = [[9., 9.]; 4];
        assert_eq!(consumer.read(&mut rest), (3, 0));
        assert_eq!(rest, [[3., -3.], [4., -4.], [5., -5.], [0., 0.]]);
        assert_eq!(producer.queued(), 0);
        assert_eq!(observer.queued(), 0);
    }

    #[test]
    fn read_interleaved_downmixes_mono_and_rejects_invalid_channels_without_overflow() {
        let (mut producer, mut consumer, _) = channel(4);
        assert_eq!(
            write_slice(&mut producer, &[1.0, -0.5, 0.25, 0.75, -1.0, -1.0]),
            3
        );

        let mut mono_f32 = [9.0f32; 4];
        assert_eq!(consumer.read_interleaved(&mut mono_f32, 1), Some((4, 3, 0)));
        assert_eq!(mono_f32, [0.25, 0.5, -1.0, 0.0]);

        assert_eq!(write_slice(&mut producer, &[1.0, 0.0, -1.0, -1.0]), 2);
        let mut mono_i16 = [123i16; 3];
        assert_eq!(consumer.read_interleaved(&mut mono_i16, 1), Some((3, 2, 0)));
        assert_eq!(mono_i16, [16384, -32768, 0]);

        assert_eq!(write_slice(&mut producer, &[0.5, -0.5]), 1);
        let mut bad_ch = [7.0f32; 4];
        assert_eq!(consumer.read_interleaved(&mut bad_ch, 4), None);
        assert_eq!(bad_ch, [0.0; 4]);

        let mut odd_stereo = [7.0f32; 3];
        assert_eq!(consumer.read_interleaved(&mut odd_stereo, 2), None);
        assert_eq!(odd_stereo, [0.0; 3]);
    }

    #[test]
    fn converts_and_saturates_i16_stereo_frames() {
        let (mut producer, mut consumer, _) = channel(4);
        assert_eq!(
            write_slice(&mut producer, &[0.0, 0.5, 2.0, -2.0, -0.25, 1.0]),
            3
        );
        let mut out = [[1i16, 1i16]; 4];
        assert_eq!(consumer.read(&mut out), (3, 0));
        assert_eq!(
            out,
            [[0, 16384], [i16::MAX, i16::MIN], [-8192, i16::MAX], [0, 0]]
        );
    }

    #[test]
    fn write_clamps_to_remaining_free_capacity_without_overwriting_unread_frames() {
        let (mut producer, mut consumer, _) = channel(4);
        assert_eq!(write_slice(&mut producer, &[1., -1., 2., -2., 3., -3.]), 3);
        assert_eq!(write_slice(&mut producer, &[4., -4., 5., -5., 6., -6.]), 1);
        assert_eq!(producer.queued(), 4);
        assert_eq!(write_slice(&mut producer, &[7., -7.]), 0);

        let mut out = [[0., 0.]; 4];
        assert_eq!(consumer.read(&mut out), (4, 0));
        assert_eq!(out, [[1., -1.], [2., -2.], [3., -3.], [4., -4.]]);
        assert_eq!(producer.queued(), 0);
    }

    #[test]
    fn rewind_respects_guard_frames_and_overwrites_rewound_tail() {
        let (mut producer, mut consumer, observer) = channel(8);
        let initial = [
            1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0, -4.0, 5.0, -5.0, 6.0, -6.0,
        ];
        assert_eq!(write_slice(&mut producer, &initial), 6);
        assert_eq!(observer.queued(), 6);

        // Guard of 2 frames allows rewinding at most 4 frames.
        assert_eq!(producer.rewind(usize::MAX, 2), 4);
        assert_eq!(producer.queued(), 2);
        assert_eq!(observer.queued(), 2);

        // Further rewind cannot eat into the guard.
        assert_eq!(producer.rewind(4, 2), 0);
        assert_eq!(producer.rewind(0, 0), 0);

        // Overwrite the rewound tail with new frames and verify exact continuity.
        assert_eq!(
            write_slice(&mut producer, &[30.0, -30.0, 40.0, -40.0, 50.0, -50.0]),
            3
        );
        assert_eq!(observer.queued(), 5);

        let mut out = [[0.0, 0.0]; 5];
        assert_eq!(consumer.read(&mut out), (5, 0));
        assert_eq!(
            out,
            [
                [1.0, -1.0],
                [2.0, -2.0],
                [30.0, -30.0],
                [40.0, -40.0],
                [50.0, -50.0],
            ]
        );
    }

    #[test]
    fn handles_u32_cursor_wraparound_for_write_read_and_rewind() {
        let (mut producer, mut consumer, observer) = channel_with_cursor(8, u32::MAX - 2);
        assert_eq!(
            write_slice(
                &mut producer,
                &[
                    1.0, -1.0, 2.0, -2.0, 3.0, -3.0, 4.0, -4.0, 5.0, -5.0, 6.0, -6.0
                ]
            ),
            6
        );
        assert_eq!(producer.queued(), 6);
        assert_eq!(observer.queued(), 6);

        // Rewind back across 0 -> u32::MAX boundary while keeping 2 guard frames.
        assert_eq!(producer.rewind(4, 2), 4);
        assert_eq!(producer.queued(), 2);
        assert_eq!(observer.queued(), 2);

        // Refill across u32::MAX -> 0 again.
        assert_eq!(
            write_slice(&mut producer, &[30.0, -30.0, 40.0, -40.0, 50.0, -50.0]),
            3
        );
        assert_eq!(producer.queued(), 5);
        assert_eq!(observer.queued(), 5);

        let mut head = [[0.0, 0.0]; 2];
        assert_eq!(consumer.read(&mut head), (2, 3));
        assert_eq!(head, [[1.0, -1.0], [2.0, -2.0]]);

        let mut tail = [[0.0, 0.0]; 3];
        assert_eq!(consumer.read(&mut tail), (3, 0));
        assert_eq!(tail, [[30.0, -30.0], [40.0, -40.0], [50.0, -50.0]]);
        assert_eq!(observer.queued(), 0);
    }

    #[test]
    fn concurrent_spsc_with_random_rewinds_and_observer_stays_consistent() {
        const CAPACITY: usize = 256;
        const GUARD: usize = 32;
        const TARGET_CONSUMED: usize = 200_000;

        let (mut producer, mut consumer, observer) = channel(CAPACITY);
        let done = Arc::new(AtomicBool::new(false));
        let done_obs = Arc::clone(&done);

        let watcher = thread::spawn(move || {
            let mut samples = 0usize;
            while !done_obs.load(AtomicOrdering::Acquire) {
                let q = observer.queued();
                assert!(q <= CAPACITY, "observer reported {q} > {CAPACITY}");
                samples += 1;
                if samples.is_multiple_of(64) {
                    thread::yield_now();
                }
            }
            assert!(observer.queued() <= CAPACITY);
        });

        let done_prod = Arc::clone(&done);
        let writer = thread::spawn(move || {
            let mut next_seq = 0usize;
            let mut rng = 0x1234_5678_9abc_def0u64;
            while !done_prod.load(AtomicOrdering::Acquire) {
                rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
                let step = (rng >> 32) as usize;
                if step.is_multiple_of(5) {
                    let max_rew = (step % 96) + 1;
                    let rewound = producer.rewind(max_rew, GUARD);
                    next_seq -= rewound;
                }
                let batch = (step % 64) + 1;
                let wrote = producer.write_with(batch, |dst| {
                    for frame in dst.as_chunks_mut::<2>().0 {
                        let val = next_seq as f32;
                        frame[0] = val;
                        frame[1] = -val;
                        next_seq += 1;
                    }
                });
                if wrote == 0 {
                    thread::yield_now();
                }
            }
        });

        let mut expected = 0usize;
        let mut rng = 0xfedc_ba98_7654_3210u64;
        let mut buf = [[0.0f32, 0.0f32]; 48];
        while expected < TARGET_CONSUMED {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let want = (((rng >> 32) as usize) % buf.len() + 1).min(TARGET_CONSUMED - expected);
            let (filled, remaining) = consumer.read(&mut buf[..want]);
            assert!(remaining <= CAPACITY);
            for &[left, right] in &buf[..filled] {
                let val = expected as f32;
                assert_eq!(left, val, "stream discontinuity at frame {expected}");
                assert_eq!(right, -val, "channel mismatch at frame {expected}");
                expected += 1;
            }
            if filled == 0 {
                thread::yield_now();
            }
        }

        done.store(true, AtomicOrdering::Release);
        writer.join().expect("producer thread panicked");
        watcher.join().expect("observer thread panicked");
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
