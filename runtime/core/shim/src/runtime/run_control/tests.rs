use super::*;
use std::{sync::mpsc, thread, time::Duration};

mod editing;
mod waiters;

struct Fixture;

impl Fixture {
    fn child(name: &str) -> bool {
        crate::runtime::tests::isolated(&format!("runtime::run_control::tests::{name}"))
    }

    fn complete() -> ! {
        crate::runtime::tests::isolated_complete()
    }
}

#[test]
fn notification_failure_clears_pause_without_resetting_a_concurrent_stop() {
    let control = RunControl::default();
    let failed = control.suspend(|| Err(io::Error::from_raw_os_error(libc::EIO)));
    assert_eq!(failed.err().unwrap().raw_os_error(), Some(libc::EIO));
    assert!(!control.is_paused_or_stopping());
    drop(control.enter().unwrap().unwrap());
    let failed = control.suspend(|| {
        control.request_stop()?;
        Err(io::Error::from_raw_os_error(libc::ENOSPC))
    });
    assert_eq!(failed.err().unwrap().raw_os_error(), Some(libc::ENOSPC));
    assert_eq!(control.word().load(Ordering::Acquire), STOP);
    assert!(control.enter().unwrap().is_none());
    drop(control.suspend(|| Ok(())).unwrap());
    assert_eq!(control.word().load(Ordering::Acquire), STOP);
    control.request_stop().unwrap();
    assert!(control.enter().unwrap().is_none());
}

#[test]
fn suspend_if_false_skips_pause_notify_and_permit_wait() {
    let control = RunControl::default();
    let _permit = control.enter().unwrap().unwrap();
    let mut notified = false;
    let pause = control
        .suspend_if(
            || false,
            || {
                notified = true;
                Err(io::Error::from_raw_os_error(libc::EIO))
            },
        )
        .unwrap();
    assert!(pause.is_none());
    assert!(!notified);
    assert!(!control.is_paused_or_stopping());
}
