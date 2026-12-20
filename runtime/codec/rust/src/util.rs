//! Shared internal utilities for `asl-codec`: re-exported unpoisoning lock traits and
//! `EINTR`-retrying `pread`.

#[cfg(target_os = "android")]
use std::os::fd::BorrowedFd;

#[cfg(target_os = "android")]
use rustix::io::{Errno, pread};

#[cfg(target_os = "android")]
pub(crate) use asl_foundation::sync::RwLockUnpoisonExt;
pub(crate) use asl_foundation::sync::{CondvarUnpoisonExt, MutexUnpoisonExt};

/// Reads up to `dst.len()` bytes from `fd` starting at `offset`, retrying on `EINTR` and stopping
/// cleanly on short EOF.
#[cfg(target_os = "android")]
pub(crate) fn pread_all_or_eof(
    fd: BorrowedFd<'_>,
    dst: &mut [u8],
    offset: u64,
) -> Result<usize, Errno> {
    let mut filled = 0usize;
    while filled < dst.len() {
        match pread(fd, &mut dst[filled..], offset + filled as u64) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(Errno::INTR) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(filled)
}
