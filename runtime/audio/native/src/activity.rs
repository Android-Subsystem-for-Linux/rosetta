use tokio::sync::watch;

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
}
