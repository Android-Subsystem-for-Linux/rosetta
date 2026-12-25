//! Shared internal utilities for `asl-graphics`: re-exported unpoisoning lock traits and
//! `EINTR`-retrying `pread` loops.

use std::mem::MaybeUninit;
use std::os::fd::BorrowedFd;

use rustix::io::{Errno, pread};

#[allow(unused_imports, reason = "re-exported for display submodules")]
pub(crate) use asl_foundation::sync::{CondvarUnpoisonExt, MutexUnpoisonExt, RwLockUnpoisonExt};

#[derive(Clone, Copy, Debug)]
pub(crate) enum PreadError {
    Truncated,
    Io,
}

/// Reads exactly `dst.len()` bytes from `fd` starting at `offset`, retrying on `EINTR`.
#[allow(dead_code, reason = "used by Android Native2dStore")]
pub(crate) fn pread_exact_bytes(
    fd: BorrowedFd<'_>,
    dst: &mut [u8],
    offset: u64,
) -> Result<(), PreadError> {
    let mut off = 0usize;
    while off < dst.len() {
        match pread(fd, &mut dst[off..], offset + off as u64) {
            Ok(0) => return Err(PreadError::Truncated),
            Ok(n) => off += n,
            Err(Errno::INTR) => {}
            Err(_) => return Err(PreadError::Io),
        }
    }
    Ok(())
}

/// Reads exactly `dst.len()` bytes into an uninitialized buffer, retrying on `EINTR`.
#[allow(dead_code, reason = "used by Android Native2dStore SHM uploads")]
pub(crate) fn pread_exact_uninit<'a>(
    fd: BorrowedFd<'_>,
    dst: &'a mut [MaybeUninit<u8>],
    mut offset: u64,
) -> Result<&'a [u8], PreadError> {
    let mut pos = 0usize;
    while pos < dst.len() {
        let (init, _) = match pread(fd, &mut dst[pos..], offset) {
            Ok(pair) => pair,
            Err(Errno::INTR) => continue,
            Err(_) => return Err(PreadError::Io),
        };
        if init.is_empty() {
            return Err(PreadError::Truncated);
        }
        let n = init.len();
        pos += n;
        offset += n as u64;
    }
    // SAFETY: Loop exits only when `pos == dst.len()`, so every byte in `dst` is initialized.
    Ok(unsafe { std::slice::from_raw_parts(dst.as_ptr().cast::<u8>(), dst.len()) })
}

/// Returns current `CLOCK_MONOTONIC` timestamp in nanoseconds.
pub(crate) fn monotonic_time_ns() -> u64 {
    let ts = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    (ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64)
}
