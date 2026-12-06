use std::{
    future::Future,
    pin::Pin,
    sync::Mutex,
    task::{Context, Poll, Waker},
};

struct State {
    active: bool,
    delivered: bool,
    closed: bool,
    waker: Option<Waker>,
}

/// Latest-state playback demand signal shared between the PA sink thread and UniFFI async callers.
pub(crate) struct ActivitySignal {
    state: Mutex<State>,
}

impl ActivitySignal {
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new(State {
                active: false,
                delivered: false,
                closed: false,
                waker: None,
            }),
        }
    }

    pub(crate) fn set(&self, active: bool) {
        let waker = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.closed || state.active == active {
                return;
            }
            state.active = active;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn close(&self) {
        let waker = {
            let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
            if state.closed {
                return;
            }
            state.closed = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn next(&self) -> NextActivity<'_> {
        NextActivity {
            signal: self,
            registered: false,
        }
    }
}

pub(crate) struct NextActivity<'a> {
    signal: &'a ActivitySignal,
    registered: bool,
}

impl Future for NextActivity<'_> {
    type Output = Option<bool>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self
            .signal
            .state
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if state.active != state.delivered {
            let next = state.active;
            state.delivered = next;
            self.registered = false;
            return Poll::Ready(Some(next));
        }
        if state.closed {
            self.registered = false;
            return Poll::Ready(None);
        }
        state.waker = Some(cx.waker().clone());
        self.registered = true;
        Poll::Pending
    }
}

impl Drop for NextActivity<'_> {
    fn drop(&mut self) {
        if self.registered {
            let mut state = self
                .signal
                .state
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            state.waker = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::task::Wake;

    struct CounterWaker(AtomicUsize);

    impl Wake for CounterWaker {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn context(waker: &Arc<CounterWaker>) -> Waker {
        Waker::from(Arc::clone(waker))
    }

    #[test]
    fn delivers_transitions_coalesces_and_drains_before_close() {
        let signal = ActivitySignal::new();
        let wakes = Arc::new(CounterWaker(AtomicUsize::new(0)));
        let waker = context(&wakes);
        let mut cx = Context::from_waker(&waker);

        let mut next = signal.next();
        assert_eq!(Pin::new(&mut next).poll(&mut cx), Poll::Pending);

        signal.set(true);
        assert_eq!(wakes.0.load(Ordering::Relaxed), 1);
        assert_eq!(Pin::new(&mut next).poll(&mut cx), Poll::Ready(Some(true)));

        // Rapid off->on before polling coalesces to the already-delivered state.
        signal.set(false);
        signal.set(true);
        let mut idle = signal.next();
        assert_eq!(Pin::new(&mut idle).poll(&mut cx), Poll::Pending);

        // Dropping a pending future clears its stored waker.
        drop(idle);
        assert!(signal.state.lock().unwrap().waker.is_none());

        // Shutdown flushes the trailing false edge before ending the stream with None.
        signal.set(false);
        signal.close();
        assert_eq!(
            Pin::new(&mut signal.next()).poll(&mut cx),
            Poll::Ready(Some(false))
        );
        assert_eq!(
            Pin::new(&mut signal.next()).poll(&mut cx),
            Poll::Ready(None)
        );
    }
}
