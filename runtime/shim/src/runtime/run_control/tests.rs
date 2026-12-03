use super::*;
use std::{
    process::{Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

mod editing;
mod waiters;

struct Fixture;

impl Fixture {
    fn child(name: &str) -> bool {
        let marker = "SHIM_RUN_CONTROL_CHILD";
        if std::env::var(marker).as_deref() == Ok(name) {
            return false;
        }
        let test = format!("runtime::run_control::tests::{name}");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &test, "--test-threads=1", "--nocapture"])
            .env(marker, name)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if child.try_wait().unwrap().is_some() {
                break;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "run control child deadline: {} {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            thread::sleep(Duration::from_millis(2));
        }
        let output = child.wait_with_output().unwrap();
        assert_eq!(
            output.status.code(),
            Some(73),
            "{:?}: {} {}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        true
    }

    fn complete() -> ! {
        unsafe { libc::_exit(73) }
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
