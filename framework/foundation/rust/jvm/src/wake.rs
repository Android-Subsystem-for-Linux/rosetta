//! Process-local `eventfd` wakeup primitive for interruptible blocking `poll` loops.

use std::os::fd::{BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rustix::event::{EventfdFlags, PollFd, PollFlags, Timespec, eventfd, poll};
use rustix::io::Errno;

/// Non-blocking `eventfd` paired with blocking `poll` waits so `close()` can wake blocked
/// readers/writers/acceptors without calling `shutdown()` on a potentially shared FD.
pub struct WakeEvent {
    fd: OwnedFd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitOutcome {
    Ready(PollFlags),
    Woken,
    TimedOut,
}

impl WakeEvent {
    pub fn new() -> Result<Self, Errno> {
        let fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        Ok(Self { fd })
    }

    pub fn notify(&self) {
        let _ = rustix::io::write(&self.fd, &1u64.to_ne_bytes());
    }

    /// Waits until `target` becomes ready for `events`, `self` is signaled, `closed` becomes true,
    /// or `deadline` expires.
    pub fn wait_fd(
        &self,
        target: BorrowedFd<'_>,
        events: PollFlags,
        deadline: Option<Instant>,
        closed: &AtomicBool,
    ) -> Result<WaitOutcome, Errno> {
        loop {
            if closed.load(Ordering::Acquire) {
                return Ok(WaitOutcome::Woken);
            }
            let timeout = match remaining_timeout(deadline) {
                TimeoutStep::Expired => return Ok(WaitOutcome::TimedOut),
                TimeoutStep::Wait(ts) => ts,
            };
            let mut pfds = [
                PollFd::new(&target, events),
                PollFd::new(&self.fd, PollFlags::IN),
            ];
            match poll(&mut pfds, timeout.as_ref()) {
                Ok(0) => {
                    if deadline.is_some_and(|limit| Instant::now() >= limit) {
                        return Ok(WaitOutcome::TimedOut);
                    }
                }
                Ok(_) => {
                    let wake_revents = pfds[1].revents();
                    if !wake_revents.is_empty() || closed.load(Ordering::Acquire) {
                        return Ok(WaitOutcome::Woken);
                    }
                    let revents = pfds[0].revents();
                    if !revents.is_empty() {
                        return Ok(WaitOutcome::Ready(revents));
                    }
                }
                Err(Errno::INTR) => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// Waits until `target` becomes ready for `events`, either `self` or `extra_wake` is signaled,
    /// `closed` or `extra_flag` becomes true, or `deadline` expires.
    pub fn wait_fd_or(
        &self,
        target: BorrowedFd<'_>,
        events: PollFlags,
        deadline: Option<Instant>,
        closed: &AtomicBool,
        extra_wake: &Self,
        extra_flag: &AtomicBool,
    ) -> Result<WaitOutcome, Errno> {
        loop {
            if closed.load(Ordering::Acquire) || extra_flag.load(Ordering::Acquire) {
                return Ok(WaitOutcome::Woken);
            }
            let timeout = match remaining_timeout(deadline) {
                TimeoutStep::Expired => return Ok(WaitOutcome::TimedOut),
                TimeoutStep::Wait(ts) => ts,
            };
            let mut pfds = [
                PollFd::new(&target, events),
                PollFd::new(&self.fd, PollFlags::IN),
                PollFd::new(&extra_wake.fd, PollFlags::IN),
            ];
            match poll(&mut pfds, timeout.as_ref()) {
                Ok(0) => {
                    if deadline.is_some_and(|limit| Instant::now() >= limit) {
                        return Ok(WaitOutcome::TimedOut);
                    }
                }
                Ok(_) => {
                    if !pfds[1].revents().is_empty()
                        || !pfds[2].revents().is_empty()
                        || closed.load(Ordering::Acquire)
                        || extra_flag.load(Ordering::Acquire)
                    {
                        return Ok(WaitOutcome::Woken);
                    }
                    let revents = pfds[0].revents();
                    if !revents.is_empty() {
                        return Ok(WaitOutcome::Ready(revents));
                    }
                }
                Err(Errno::INTR) => {}
                Err(err) => return Err(err),
            }
        }
    }
}

enum TimeoutStep {
    Wait(Option<Timespec>),
    Expired,
}

fn remaining_timeout(deadline: Option<Instant>) -> TimeoutStep {
    match deadline {
        Some(limit) => match limit.checked_duration_since(Instant::now()) {
            Some(rem) => TimeoutStep::Wait(Some(duration_to_timespec(rem))),
            None => TimeoutStep::Expired,
        },
        None => TimeoutStep::Wait(None),
    }
}

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: duration.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: duration.subsec_nanos() as i64,
    }
}
