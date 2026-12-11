use std::sync::Mutex;
use tokio::sync::watch;

/// Latest-state playback demand sender owned by the PA sink thread.
pub(crate) struct ActivitySender {
    tx: Mutex<Option<watch::Sender<bool>>>,
}

/// Async receiver delivering coalesced playback demand edges and draining the final edge before
/// closing with `None`.
pub(crate) struct ActivityReceiver {
    rx: watch::Receiver<bool>,
    delivered: bool,
}

pub(crate) fn channel() -> (ActivitySender, ActivityReceiver) {
    let (tx, rx) = watch::channel(false);
    (
        ActivitySender {
            tx: Mutex::new(Some(tx)),
        },
        ActivityReceiver {
            rx,
            delivered: false,
        },
    )
}

impl ActivitySender {
    pub(crate) fn set(&self, active: bool) {
        let guard = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(tx) = guard.as_ref() {
            tx.send_if_modified(|current| {
                if *current == active {
                    false
                } else {
                    *current = active;
                    true
                }
            });
        }
    }

    pub(crate) fn close(&self) {
        let mut guard = self
            .tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.take();
    }
}

impl ActivityReceiver {
    pub(crate) async fn next(&mut self) -> Option<bool> {
        let delivered = self.delivered;
        match self.rx.wait_for(|&active| active != delivered).await {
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
    async fn delivers_transitions_coalesces_and_drains_before_close() {
        let (tx, mut rx) = channel();

        // Pending before any state change.
        {
            let mut fut = pin!(rx.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        }

        // Transition false -> true delivers Some(true).
        tx.set(true);
        assert_eq!(rx.next().await, Some(true));

        // Rapid true -> false -> true before awaiting coalesces to already-delivered state.
        tx.set(false);
        tx.set(true);
        {
            let mut fut = pin!(rx.next());
            let mut cx = Context::from_waker(Waker::noop());
            assert_eq!(fut.as_mut().poll(&mut cx), Poll::Pending);
        }

        // Shutdown flushes the trailing false edge before ending the stream with None.
        tx.set(false);
        tx.close();
        assert_eq!(rx.next().await, Some(false));
        assert_eq!(rx.next().await, None);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn close_without_pending_transition_ends_immediately() {
        let (tx, mut rx) = channel();
        tx.close();
        assert_eq!(rx.next().await, None);
    }
}
