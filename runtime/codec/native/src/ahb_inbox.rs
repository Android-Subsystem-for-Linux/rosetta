//! Synchronized inbox pairing incoming `AhbPoolReceiver` frame leases with `/dev/video33`
//! `VIDEO_ENC_CMD_QUEUE_INPUT(ENC_INPUT_KIND_AHB_POOL)` commands.
//!
//! Because `AhbPoolSender` transmits frames asynchronously over `(side_fd, ctrl_fd)` while Sentry
//! dispatches `VIDEO_ENC_CMD_QUEUE_INPUT` immediately over the codec control socket, either side
//! may arrive first. `AhbFrameInbox` buffers incoming leases by `(peer_channel_id, pool_id,
//! buf_id, generation)` and wakes waiting encoder GL threads via a `Condvar`.

use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use asl_media::ahb_pool::ReceivedAhbFrame;

use crate::util::CondvarUnpoisonExt;
use crate::util::MutexUnpoisonExt;

const MAX_BUFFERED_FRAMES: usize = 256;

type FrameKey = (u64, u64, u64, u64); // (peer_channel_id, pool_id, buf_id, generation)

struct InboxState<H> {
    frames: HashMap<FrameKey, ReceivedAhbFrame<H>>,
    order: VecDeque<FrameKey>,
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
                order: VecDeque::new(),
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
            if st.frames.len() >= MAX_BUFFERED_FRAMES {
                while let Some(oldest) = st.order.pop_front() {
                    if let Some(old_frame) = st.frames.remove(&oldest) {
                        dropped = Some(old_frame);
                        break;
                    }
                }
            }
            if st.frames.insert(key, frame).is_none() {
                st.order.push_back(key);
            }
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
            if let Some(frame) = st.frames.remove(&key) {
                return Some(frame);
            }
            if st.closed || !is_peer_alive() {
                return None;
            }
            let rem = deadline.checked_duration_since(Instant::now())?;
            let (next_st, wait_res) = self.cv.wait_timeout_unpoison(st, rem);
            st = next_st;
            if wait_res.timed_out() {
                return st.frames.remove(&key);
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
            st.order
                .retain(|&(ch, p, b, _)| !(ch == peer_channel_id && p == pool_id && b == buf_id));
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
            st.order.clear();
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

    use super::AhbFrameInbox;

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
}
