use std::sync::atomic::{AtomicU8, Ordering};
use tokio::sync::watch;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    all(target_os = "android", feature = "pulse-server"),
    derive(uniffi::Enum)
)]
pub enum FocusMode {
    Suspend,
    Duck,
    Play,
}

const FOCUS_MODE_MASK: u8 = 0b0011;
const FOCUS_CLOSED_BIT: u8 = 0b0100;

/// Lock-free, shutdown-safe Android audio focus state shared between `AudioServer` and `asl-sink`.
///
/// The closed bit is tracked independently from the mode bits so `close()` blocks concurrent
/// `set()` calls while preserving the last active focus mode for shutdown tail draining.
pub(crate) struct FocusState {
    raw: AtomicU8,
}

impl FocusState {
    pub(crate) const fn new() -> Self {
        Self {
            raw: AtomicU8::new(Self::encode(FocusMode::Suspend)),
        }
    }

    pub(crate) fn mode(&self) -> FocusMode {
        Self::decode(self.raw.load(Ordering::Acquire) & FOCUS_MODE_MASK)
    }

    /// Updates the focus mode unless closed. Returns `true` when the mode actually changed.
    pub(crate) fn set(&self, mode: FocusMode) -> bool {
        let encoded = Self::encode(mode);
        self.raw
            .try_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                ((cur & FOCUS_CLOSED_BIT) == 0).then_some(encoded)
            })
            .is_ok_and(|prev| prev != encoded)
    }

    /// Latches the terminal closed state while preserving the last active focus mode.
    pub(crate) fn close(&self) {
        self.raw.fetch_or(FOCUS_CLOSED_BIT, Ordering::AcqRel);
    }

    const fn encode(mode: FocusMode) -> u8 {
        match mode {
            FocusMode::Suspend => 0,
            FocusMode::Duck => 1,
            FocusMode::Play => 2,
        }
    }

    const fn decode(raw: u8) -> FocusMode {
        match raw {
            1 => FocusMode::Duck,
            2 => FocusMode::Play,
            _ => FocusMode::Suspend,
        }
    }
}

/// Latest playback demand together with the monotonic stream-start generation so Android can
/// distinguish a newly started stream from an existing stream whose focus was previously lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    all(target_os = "android", feature = "pulse-server"),
    derive(uniffi::Record)
)]
pub struct PlaybackActivity {
    pub active: bool,
    pub generation: u64,
}

impl PlaybackActivity {
    pub(crate) const IDLE: Self = Self {
        active: false,
        generation: 0,
    };
}

/// Latest-state playback demand sender owned by the PA sink thread.
pub(crate) struct ActivitySender {
    tx: Option<watch::Sender<PlaybackActivity>>,
}

/// Async receiver delivering coalesced playback demand transitions and draining the final edge
/// before closing with `None`.
pub(crate) struct ActivityReceiver {
    rx: watch::Receiver<PlaybackActivity>,
    delivered: PlaybackActivity,
}

pub(crate) fn channel() -> (ActivitySender, ActivityReceiver) {
    let (tx, rx) = watch::channel(PlaybackActivity::IDLE);
    (
        ActivitySender { tx: Some(tx) },
        ActivityReceiver {
            rx,
            delivered: PlaybackActivity::IDLE,
        },
    )
}

impl ActivitySender {
    pub(crate) fn set(&mut self, next: PlaybackActivity) {
        if let Some(tx) = &self.tx {
            tx.send_if_modified(|current| {
                if *current == next {
                    false
                } else {
                    *current = next;
                    true
                }
            });
        }
    }

    pub(crate) fn close(&mut self) {
        self.tx.take();
    }
}

impl ActivityReceiver {
    pub(crate) async fn next(&mut self) -> Option<PlaybackActivity> {
        let delivered = self.delivered;
        match self.rx.wait_for(|&state| state != delivered).await {
            Ok(guard) => {
                let next = *guard;
                self.delivered = next;
                Some(next)
            }
            Err(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    #[tokio::test(flavor = "current_thread")]
    async fn delivers_transitions_generation_bumps_and_drains_before_close() {
        let (mut tx, mut rx) = channel();

        // Pending before any state change.
        {
            let mut fut = pin!(rx.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        }

        let first = PlaybackActivity {
            active: true,
            generation: 1,
        };
        tx.set(first);
        assert_eq!(rx.next().await, Some(first));

        // Same `active = true` with a newer `generation` passes through.
        let second = PlaybackActivity {
            active: true,
            generation: 2,
        };
        tx.set(second);
        assert_eq!(rx.next().await, Some(second));

        // Rapid false -> same state coalesces to the already-delivered value.
        tx.set(PlaybackActivity {
            active: false,
            generation: 2,
        });
        tx.set(second);
        {
            let mut fut = pin!(rx.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        }

        // Shutdown flushes the trailing inactive edge before ending the stream with None.
        let stopped = PlaybackActivity {
            active: false,
            generation: 2,
        };
        tx.set(stopped);
        tx.close();
        assert_eq!(rx.next().await, Some(stopped));
        assert_eq!(rx.next().await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn close_without_pending_transition_ends_immediately() {
        let (mut tx, mut rx) = channel();
        tx.close();
        assert_eq!(rx.next().await, None);
    }

    #[test]
    fn focus_state_ignores_updates_after_close_and_preserves_last_mode() {
        let focus = FocusState::new();
        assert_eq!(focus.mode(), FocusMode::Suspend);
        assert!(!focus.set(FocusMode::Suspend));
        assert!(focus.set(FocusMode::Play));
        assert_eq!(focus.mode(), FocusMode::Play);
        assert!(!focus.set(FocusMode::Play));
        assert!(focus.set(FocusMode::Duck));
        assert_eq!(focus.mode(), FocusMode::Duck);

        focus.close();
        assert_eq!(focus.mode(), FocusMode::Duck);
        assert!(!focus.set(FocusMode::Suspend));
        assert!(!focus.set(FocusMode::Play));
        assert_eq!(focus.mode(), FocusMode::Duck);
    }
}
