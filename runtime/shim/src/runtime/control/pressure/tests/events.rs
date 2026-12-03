use super::*;
use std::{
    future::Future,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    task::{Context, Poll, Wake},
};

#[derive(Default)]
struct Observations {
    wakes: AtomicUsize,
    dropped: AtomicBool,
    lock_free: AtomicBool,
}

struct Observer {
    wake: Arc<PressureWake>,
    observed: Arc<Observations>,
}

impl Wake for Observer {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.observed
            .lock_free
            .store(self.wake.state.try_lock().is_ok(), Ordering::SeqCst);
        self.observed.wakes.fetch_add(1, Ordering::SeqCst);
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        self.observed
            .lock_free
            .store(self.wake.state.try_lock().is_ok(), Ordering::SeqCst);
        self.observed.dropped.store(true, Ordering::SeqCst);
    }
}

#[test]
fn bursts_coalesce_and_future_events_still_wake_the_waiter() {
    let wake = Arc::new(PressureWake::default());
    for _ in 0..1000 {
        wake.changed();
    }
    futures_lite::future::block_on(wake.wait());
    let observed = Arc::new(Observations::default());
    let waker = Waker::from(Arc::new(Observer {
        wake: Arc::clone(&wake),
        observed: Arc::clone(&observed),
    }));
    for iteration in 1..=2 {
        let mut future = Box::pin(wake.wait());
        assert_eq!(
            future.as_mut().poll(&mut Context::from_waker(&waker)),
            Poll::Pending
        );
        for _ in 0..1000 {
            wake.changed();
        }
        assert_eq!(observed.wakes.load(Ordering::SeqCst), iteration);
        assert!(observed.lock_free.load(Ordering::SeqCst));
        assert_eq!(
            future.as_mut().poll(&mut Context::from_waker(&waker)),
            Poll::Ready(())
        );
    }
    drop(waker);
    assert!(observed.dropped.load(Ordering::SeqCst));
}

#[test]
fn replacing_and_clearing_registered_wakers_drop_them_outside_the_lock() {
    let wake = Arc::new(PressureWake::default());
    let observed = Arc::new(Observations::default());
    let waker = Waker::from(Arc::new(Observer {
        wake: Arc::clone(&wake),
        observed: Arc::clone(&observed),
    }));
    let mut future = Box::pin(wake.wait());
    assert_eq!(
        future.as_mut().poll(&mut Context::from_waker(&waker)),
        Poll::Pending
    );
    drop(waker);
    assert_eq!(
        future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending
    );
    assert!(observed.dropped.load(Ordering::SeqCst));
    assert!(observed.lock_free.load(Ordering::SeqCst));
    drop(future);

    let observed = Arc::new(Observations::default());
    let waker = Waker::from(Arc::new(Observer {
        wake: Arc::clone(&wake),
        observed: Arc::clone(&observed),
    }));
    let mut future = Box::pin(wake.wait());
    assert_eq!(
        future.as_mut().poll(&mut Context::from_waker(&waker)),
        Poll::Pending
    );
    drop(future);
    drop(waker);
    wake.clear();
    assert!(observed.dropped.load(Ordering::SeqCst));
    assert!(observed.lock_free.load(Ordering::SeqCst));
}

#[test]
fn dropping_monitor_releases_a_cancelled_waiter_and_its_owned_wake_reference() {
    let wake = Arc::new(PressureWake::default());
    let monitor = PressureMonitor::new(Arc::clone(&wake)).unwrap();
    let observed = Arc::new(Observations::default());
    let waker = Waker::from(Arc::new(Observer {
        wake: Arc::clone(&wake),
        observed: Arc::clone(&observed),
    }));
    let mut future = Box::pin(wake.wait());
    assert_eq!(
        future.as_mut().poll(&mut Context::from_waker(&waker)),
        Poll::Pending
    );
    drop(future);
    drop(waker);
    assert!(!observed.dropped.load(Ordering::SeqCst));
    drop(monitor);
    assert!(observed.dropped.load(Ordering::SeqCst));
    assert!(observed.lock_free.load(Ordering::SeqCst));
    assert_eq!(Arc::strong_count(&wake), 1);
}
