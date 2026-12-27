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
        self.wait_fd_with_extra(target, events, deadline, closed, None)
    }

    /// Same as [`Self::wait_fd`], additionally waking if `extra_wake` is signaled (e.g. a
    /// read-half shutdown event that must not disturb concurrent writers).
    pub fn wait_fd_with_extra(
        &self,
        target: BorrowedFd<'_>,
        events: PollFlags,
        deadline: Option<Instant>,
        closed: &AtomicBool,
        extra_wake: Option<&WakeEvent>,
    ) -> Result<WaitOutcome, Errno> {
        loop {
            if closed.load(Ordering::Acquire) {
                return Ok(WaitOutcome::Woken);
            }
            let timeout = match deadline {
                Some(limit) => {
                    let Some(rem) = limit.checked_duration_since(Instant::now()) else {
                        return Ok(WaitOutcome::TimedOut);
                    };
                    Some(duration_to_timespec(rem))
                }
                None => None,
            };
            let poll_res = match extra_wake {
                Some(extra) => {
                    let mut pfds = [
                        PollFd::new(&target, events),
                        PollFd::new(&self.fd, PollFlags::IN),
                        PollFd::new(&extra.fd, PollFlags::IN),
                    ];
                    poll(&mut pfds, timeout.as_ref()).map(|n| {
                        (
                            n,
                            pfds[0].revents(),
                            !pfds[1].revents().is_empty() || !pfds[2].revents().is_empty(),
                        )
                    })
                }
                None => {
                    let mut pfds = [
                        PollFd::new(&target, events),
                        PollFd::new(&self.fd, PollFlags::IN),
                    ];
                    poll(&mut pfds, timeout.as_ref())
                        .map(|n| (n, pfds[0].revents(), !pfds[1].revents().is_empty()))
                }
            };
            match poll_res {
                Ok((0, _, _)) => {
                    if deadline.is_some_and(|limit| Instant::now() >= limit) {
                        return Ok(WaitOutcome::TimedOut);
                    }
                }
                Ok((_, revents, woke)) => {
                    if woke || closed.load(Ordering::Acquire) {
                        return Ok(WaitOutcome::Woken);
                    }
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

fn duration_to_timespec(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: duration.as_secs().min(i64::MAX as u64) as i64,
        tv_nsec: duration.subsec_nanos() as i64,
    }
}
