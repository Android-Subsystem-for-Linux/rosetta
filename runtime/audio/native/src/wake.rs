//! MPSC `eventfd` wakeup primitive using a Dekker `SeqCst` protocol to eliminate both lost
//! wakeups and spin loops across `rosetta-sink`, Oboe callbacks, and PA core hooks.

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(feature = "pulse-server")]
use std::os::fd::RawFd;
#[cfg(test)]
use std::time::{Duration, Instant};

pub(crate) struct WakeEvent {
    fd: OwnedFd,
    waiting: AtomicBool,
    signaled: AtomicBool,
}

impl WakeEvent {
    pub(crate) fn new() -> io::Result<Self> {
        // SAFETY: `eventfd` accepts plain integer flags and returns a new owned fd or -1.
        let raw = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a newly opened valid file descriptor exclusively owned by `Self`.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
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
            let one: u64 = 1;
            // SAFETY: `self.fd` stays open for the lifetime of `WakeEvent`, and `one` matches the
            // 8-byte `eventfd(2)` write contract.
            let _ = unsafe {
                libc::write(
                    self.fd.as_raw_fd(),
                    (&raw const one).cast::<libc::c_void>(),
                    size_of::<u64>(),
                )
            };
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
        let mut count: u64 = 0;
        // SAFETY: `self.fd` is a live non-blocking `eventfd`; `count` is an 8-byte output buffer.
        let _ = unsafe {
            libc::read(
                self.fd.as_raw_fd(),
                (&raw mut count).cast::<libc::c_void>(),
                size_of::<u64>(),
            )
        };
    }

    #[cfg(test)]
    pub(crate) fn wait_timeout(&self, timeout: Duration) -> bool {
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
            let ms = i32::try_from(remaining.as_millis())
                .unwrap_or(i32::MAX)
                .max(1);
            let mut pfd = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: `pfd` points to one valid `pollfd` struct with a live fd.
            let rc = unsafe { libc::poll(&raw mut pfd, 1, ms) };
            if rc < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            let readable = rc > 0 && (pfd.revents & libc::POLLIN) != 0;
            self.after_poll(readable);
            return readable;
        }
    }
}
