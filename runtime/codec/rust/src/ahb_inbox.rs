//! Synchronized inbox pairing incoming `AhbPoolReceiver` frame leases with `/dev/video33`
//! `VIDEO_ENC_CMD_QUEUE_INPUT(ENC_INPUT_KIND_AHB_POOL)` commands.
//!
//! Because `AhbPoolSender` transmits frames asynchronously over `(side_fd, ctrl_fd)` while Sentry
//! dispatches `VIDEO_ENC_CMD_QUEUE_INPUT` immediately over the codec control socket, either side
//! may arrive first. `AhbFrameInbox` buffers incoming leases by `(peer_channel_id, pool_id,
//! buf_id, generation)` and wakes waiting encoder GL threads via a `Condvar`.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use asl_foundation::sync::{CondvarUnpoisonExt, MutexUnpoisonExt};
use asl_media::ahb_pool::ReceivedAhbFrame;

const MAX_BUFFERED_FRAMES: usize = 256;

type FrameKey = (u64, u64, u64, u64); // (peer_channel_id, pool_id, buf_id, generation)

struct InboxState<H> {
    frames: HashMap<FrameKey, (u64, ReceivedAhbFrame<H>)>,
    next_seq: u64,
    closed: bool,
}

/// Thread-safe rendezvous table between `AhbPoolReceiver`'s `on_frame` callback and encoder GL
/// worker threads.
pub struct AhbFrameInbox<H> {
    state: Mutex<InboxState<H>>,
    cv: Condvar,
}

impl<H> Default for AhbFrameInbox<H> {
    fn default() -> Self {
        Self::new()
    }
}

impl<H> AhbFrameInbox<H> {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(InboxState {
                frames: HashMap::new(),
                next_seq: 1,
                closed: false,
            }),
            cv: Condvar::new(),
        }
    }

    /// Inserts a received AHB lease and wakes any encoder worker waiting for it.
    /// Returns any overflow-evicted oldest frame so the caller can release its lease cleanly.
    pub fn push(&self, frame: ReceivedAhbFrame<H>) -> Option<ReceivedAhbFrame<H>> {
        let key = (
            frame.peer_channel_id,
            frame.pool_id,
            frame.buf_id,
            frame.generation,
        );
        let evicted = {
            let mut st = self.state.lock_unpoison();
            let mut dropped = None;
            if st.frames.len() >= MAX_BUFFERED_FRAMES
                && !st.frames.contains_key(&key)
                && let Some(oldest_key) = st
                    .frames
                    .iter()
                    .min_by_key(|(_, (seq, _))| *seq)
                    .map(|(&k, _)| k)
                && let Some((_, old_frame)) = st.frames.remove(&oldest_key)
            {
                dropped = Some(old_frame);
            }
            let seq = st.next_seq;
            st.next_seq = st.next_seq.wrapping_add(1);
            st.frames.insert(key, (seq, frame));
            dropped
        };
        self.cv.notify_all();
        evicted
    }

    /// Waits up to `timeout` for the matching `(peer_channel_id, pool_id, buf_id, generation)`
    /// lease to arrive from `AhbPoolReceiver`, waking early if `is_peer_alive` turns `false` or
    /// the inbox is closed.
    pub fn take_timeout(
        &self,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        timeout: Duration,
        is_peer_alive: impl Fn() -> bool,
    ) -> Option<ReceivedAhbFrame<H>> {
        let key = (peer_channel_id, pool_id, buf_id, generation);
        let deadline = Instant::now() + timeout;
        let mut st = self.state.lock_unpoison();
        loop {
            if let Some((_, frame)) = st.frames.remove(&key) {
                return Some(frame);
            }
            if st.closed || !is_peer_alive() {
                return None;
            }
            let rem = deadline.checked_duration_since(Instant::now())?;
            let (next_st, wait_res) = self.cv.wait_timeout_unpoison(st, rem);
            st = next_st;
            if wait_res.timed_out() {
                return st.frames.remove(&key).map(|(_, f)| f);
            }
        }
    }

    /// Purges any buffered leases matching `(peer_channel_id, pool_id, buf_id)` when the receiver
    /// evicts or disconnects a peer.
    pub fn purge_buffer(&self, peer_channel_id: u64, pool_id: u64, buf_id: u64) -> usize {
        let removed = {
            let mut st = self.state.lock_unpoison();
            let before = st.frames.len();
            st.frames.retain(|&(ch, p, b, _), _| {
                !(ch == peer_channel_id && p == pool_id && b == buf_id)
            });
            before - st.frames.len()
        };
        self.cv.notify_all();
        removed
    }

    /// Closes the inbox and wakes all blocked waiters immediately.
    pub fn close(&self) {
        {
            let mut st = self.state.lock_unpoison();
            st.closed = true;
            st.frames.clear();
        }
        self.cv.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use asl_media::ahb_pool::{AhbBufferMeta, ReceivedAhbFrame};

    use super::{AhbFrameInbox, MAX_BUFFERED_FRAMES};

    fn make_frame(ch: u64, pool: u64, buf: u64, generation: u64) -> ReceivedAhbFrame<u64> {
        ReceivedAhbFrame {
            peer_channel_id: ch,
            pool_id: pool,
            buf_id: buf,
            generation,
            handle: buf * 10 + generation,
            buffer_meta: AhbBufferMeta {
                width: 640,
                height: 480,
                format: 1,
                usage: 0x100,
            },
            crop: [0, 0, 640, 480],
            dataspace: 0,
            acquire_fence: None,
        }
    }

    #[test]
    fn delivers_frames_before_or_after_waiter_starts() {
        let inbox = Arc::new(AhbFrameInbox::new());

        // Push before take.
        assert!(inbox.push(make_frame(1, 2, 3, 4)).is_none());
        let got = inbox
            .take_timeout(1, 2, 3, 4, Duration::from_millis(50), || true)
            .expect("immediate hit");
        assert_eq!(got.handle, 34);

        // Wait before push.
        let producer = Arc::clone(&inbox);
        let handle = thread::spawn(move || {
            thread::sleep(Duration::from_millis(15));
            producer.push(make_frame(1, 2, 3, 5));
        });
        let got2 = inbox
            .take_timeout(1, 2, 3, 5, Duration::from_secs(1), || true)
            .expect("woken hit");
        assert_eq!(got2.handle, 35);
        handle.join().expect("join");
    }

    #[test]
    fn purge_and_timeout_behave_cleanly() {
        let inbox = AhbFrameInbox::new();
        inbox.push(make_frame(9, 1, 2, 1));
        inbox.push(make_frame(9, 1, 2, 2));
        inbox.push(make_frame(9, 1, 3, 1));

        assert_eq!(inbox.purge_buffer(9, 1, 2), 2);
        assert!(
            inbox
                .take_timeout(9, 1, 2, 1, Duration::from_millis(15), || true)
                .is_none()
        );
        assert!(
            inbox
                .take_timeout(9, 1, 3, 1, Duration::from_millis(15), || true)
                .is_some()
        );
    }

    #[test]
    fn steady_state_push_take_stays_bounded_and_overflow_evicts_oldest() {
        let inbox = AhbFrameInbox::new();
        for g in 1..=2_000u64 {
            assert!(inbox.push(make_frame(1, 1, 1, g)).is_none());
            let got = inbox
                .take_timeout(1, 1, 1, g, Duration::from_millis(10), || true)
                .expect("steady take");
            assert_eq!(got.generation, g);
        }
        assert!(inbox.state.lock().unwrap().frames.is_empty());

        for g in 1..=(MAX_BUFFERED_FRAMES as u64) {
            assert!(inbox.push(make_frame(1, 1, 2, g)).is_none());
        }
        let evicted = inbox
            .push(make_frame(1, 1, 2, (MAX_BUFFERED_FRAMES as u64) + 1))
            .expect("oldest frame evicted at capacity");
        assert_eq!(evicted.generation, 1);
        assert_eq!(
            inbox.state.lock().unwrap().frames.len(),
            MAX_BUFFERED_FRAMES
        );
    }
}
