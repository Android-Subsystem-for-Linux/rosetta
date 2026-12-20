//! MPSC `eventfd` wakeup primitive using a Dekker `SeqCst` protocol to eliminate both lost
//! wakeups and spin loops across `asl-sink`, Oboe callbacks, and PA core hooks.

#![forbid(unsafe_code)]

use std::{
    io,
    os::fd::OwnedFd,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(feature = "pulse-server")]
use std::os::fd::{AsRawFd, RawFd};
#[cfg(test)]
use std::time::{Duration, Instant};

use rustix::event::{EventfdFlags, eventfd};
#[cfg(any(test, feature = "pulse-server"))]
use rustix::io::read;
use rustix::io::write;

pub(crate) struct WakeEvent {
    fd: OwnedFd,
    waiting: AtomicBool,
    signaled: AtomicBool,
}

impl WakeEvent {
    pub(crate) fn new() -> io::Result<Self> {
        let fd =
            eventfd(0, EventfdFlags::NONBLOCK | EventfdFlags::CLOEXEC).map_err(io::Error::from)?;
        Ok(Self {
            fd,
            waiting: AtomicBool::new(false),
            signaled: AtomicBool::new(false),
        })
    }

    #[cfg(feature = "pulse-server")]
    pub(crate) fn raw_fd(&self) -> RawFd {
        self.fd.as_raw_fd()
    }

    /// Clears any latched signal at the top of each sink loop iteration before inspecting state.
    #[cfg(any(test, feature = "pulse-server"))]
    pub(crate) fn clear_signal(&self) {
        self.signaled.store(false, Ordering::SeqCst);
    }

    /// Wakes the sleeping sink poll if it is currently blocked (MPSC, lock-free, real-time safe).
    pub(crate) fn signal(&self) {
        if !self.signaled.swap(true, Ordering::SeqCst) && self.waiting.load(Ordering::SeqCst) {
            let _ = write(&self.fd, &1u64.to_ne_bytes());
        }
    }

    /// Arms sleep tracking before entering `ppoll`. Returns `true` when a signal was already
    /// pending and consumed, meaning the caller should skip sleeping.
    #[cfg(any(test, feature = "pulse-server"))]
    pub(crate) fn before_poll(&self) -> bool {
        self.waiting.store(true, Ordering::SeqCst);
        if self.signaled.swap(false, Ordering::SeqCst) {
            self.waiting.store(false, Ordering::Relaxed);
            return true;
        }
        false
    }

    /// Disarms sleep tracking after leaving `ppoll` and drains the `eventfd` counter when readable.
    #[cfg(any(test, feature = "pulse-server"))]
    pub(crate) fn after_poll(&self, readable: bool) {
        self.waiting.store(false, Ordering::SeqCst);
        if readable {
            self.drain();
        }
    }

    #[cfg(any(test, feature = "pulse-server"))]
    fn drain(&self) {
        let mut count = [0u8; size_of::<u64>()];
        let _ = read(&self.fd, &mut count);
    }

    #[cfg(test)]
    pub(crate) fn wait_timeout(&self, timeout: Duration) -> bool {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};

        if self.before_poll() {
            self.drain();
            return true;
        }
        let deadline = Instant::now() + timeout;
        loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                self.after_poll(false);
                return false;
            };
            if remaining.is_zero() {
                self.after_poll(false);
                return false;
            }
            let ts = Timespec {
                tv_sec: remaining.as_secs() as _,
                tv_nsec: remaining.subsec_nanos() as _,
            };
            let mut pfds = [PollFd::new(&self.fd, PollFlags::IN)];
            match poll(&mut pfds, Some(&ts)) {
                Err(rustix::io::Errno::INTR) => {}
                Ok(n) => {
                    let readable = n > 0 && pfds[0].revents().contains(PollFlags::IN);
                    self.after_poll(readable);
                    return readable;
                }
                Err(_) => {
                    self.after_poll(false);
                    return false;
                }
            }
        }
    }
}
