//! Shared FD duplication, bounded `pread` slice reader, and borrowed FD `write_all` used by
//! `erofs` and `zstd_tar`.

use std::{
    io::{self, Read},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
};

use rustix::io::{Errno, fcntl_dupfd_cloexec, pread, write};

pub(crate) enum FdReadError {
    UnexpectedEof { offset: u64, remaining: usize },
    Os { errno: i32 },
}

#[allow(
    unsafe_code,
    reason = "Borrow raw integer FD across UniFFI boundary solely for immediate fcntl_dupfd_cloexec"
)]
pub(crate) fn dup_borrowed_fd(raw_fd: i32) -> Result<OwnedFd, (i32, String)> {
    if raw_fd < 0 {
        return Err((libc::EBADF, format!("negative fd {raw_fd}")));
    }
    // SAFETY: `raw_fd >= 0` is verified above and caller guarantees it remains open during this call.
    let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
    fcntl_dupfd_cloexec(borrowed, 0).map_err(|err| {
        (
            err.raw_os_error(),
            format!("F_DUPFD_CLOEXEC fd={raw_fd}: {err}"),
        )
    })
}

pub(crate) fn pread_exact(
    fd: &OwnedFd,
    mut offset: u64,
    mut dst: &mut [u8],
) -> Result<(), FdReadError> {
    while !dst.is_empty() {
        match pread(fd.as_fd(), &mut *dst, offset) {
            Ok(0) => {
                return Err(FdReadError::UnexpectedEof {
                    offset,
                    remaining: dst.len(),
                });
            }
            Ok(n) => {
                offset += n as u64;
                dst = &mut dst[n..];
            }
            Err(Errno::INTR) => continue,
            Err(err) => {
                return Err(FdReadError::Os {
                    errno: err.raw_os_error(),
                });
            }
        }
    }
    Ok(())
}

#[allow(
    unsafe_code,
    reason = "Borrow raw writable FD across UniFFI boundary for synchronous write_all"
)]
pub(crate) fn write_all_borrowed_fd(raw_fd: i32, mut data: &[u8]) -> Result<(), (i32, String)> {
    if raw_fd < 0 {
        return Err((libc::EBADF, format!("negative fd {raw_fd}")));
    }
    // SAFETY: `raw_fd >= 0` is verified above and caller guarantees it stays open and writable during the call.
    let borrowed = unsafe { BorrowedFd::borrow_raw(raw_fd) };
    while !data.is_empty() {
        match write(borrowed, data) {
            Ok(0) => {
                return Err((libc::EIO, format!("short write (0 bytes) to fd={raw_fd}")));
            }
            Ok(n) => data = &data[n..],
            Err(Errno::INTR) => continue,
            Err(err) => {
                return Err((
                    err.raw_os_error(),
                    format!("write fd={raw_fd} len={}: {err}", data.len()),
                ));
            }
        }
    }
    Ok(())
}

/// Bounded `std::io::Read` view backed by `pread` over `[pos .. end)` of an owned descriptor.
pub(crate) struct FdSliceReader {
    fd: OwnedFd,
    pos: u64,
    end: u64,
}

impl FdSliceReader {
    pub(crate) fn new(fd: OwnedFd, start_offset: u64, end_offset: u64) -> Self {
        Self {
            fd,
            pos: start_offset,
            end: end_offset,
        }
    }
}

impl Read for FdSliceReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.end.saturating_sub(self.pos);
        if remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let limit = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        loop {
            match pread(self.fd.as_fd(), &mut buf[..limit], self.pos) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("unexpected EOF reading source fd at offset {}", self.pos),
                    ));
                }
                Ok(n) => {
                    self.pos += n as u64;
                    return Ok(n);
                }
                Err(Errno::INTR) => continue,
                Err(err) => return Err(io::Error::from_raw_os_error(err.raw_os_error())),
            }
        }
    }
}
