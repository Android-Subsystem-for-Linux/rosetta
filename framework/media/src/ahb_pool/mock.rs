//! Shared test-only [`AhbTransport`] mock implementation for host unit tests across
//! `framework/media` and consumer runtime crates (`graphics`, `camera`, `codec`).

use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{AhbBufferMeta, AhbTransport};

/// Lightweight mock hardware buffer handle carrying a test `tag` and [`AhbBufferMeta`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MockAhbHandle {
    pub tag: u64,
    pub meta: AhbBufferMeta,
}

impl MockAhbHandle {
    /// Creates a mock RGBA8 handle (`format = 1`, `usage = 0x300`) with `tag` and `width x height`.
    pub fn new(tag: u64, width: u32, height: u32) -> Self {
        Self::with_meta(
            tag,
            AhbBufferMeta {
                width,
                height,
                format: 1,
                usage: 0x300,
            },
        )
    }

    /// Creates a mock handle with explicit `format` and `usage = 0`.
    pub fn with_format(tag: u64, width: u32, height: u32, format: u32) -> Self {
        Self::with_meta(
            tag,
            AhbBufferMeta {
                width,
                height,
                format,
                usage: 0,
            },
        )
    }

    /// Creates a mock handle with full [`AhbBufferMeta`].
    pub fn with_meta(tag: u64, meta: AhbBufferMeta) -> Self {
        Self { tag, meta }
    }
}

/// Shared host-test [`AhbTransport`] serializing [`MockAhbHandle`] over the `SOCK_STREAM` side
/// channel and counting handle registrations.
#[derive(Default)]
pub struct MockAhbTransport {
    sends: AtomicUsize,
    recvs: AtomicUsize,
}

impl MockAhbTransport {
    pub fn sends(&self) -> usize {
        self.sends.load(Ordering::Acquire)
    }

    pub fn recvs(&self) -> usize {
        self.recvs.load(Ordering::Acquire)
    }
}

impl AhbTransport for MockAhbTransport {
    type Handle = MockAhbHandle;

    fn describe(&self, handle: &Self::Handle) -> AhbBufferMeta {
        handle.meta
    }

    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
        let mut buf = [0u8; 28];
        buf[0..8].copy_from_slice(&handle.tag.to_le_bytes());
        buf[8..12].copy_from_slice(&handle.meta.width.to_le_bytes());
        buf[12..16].copy_from_slice(&handle.meta.height.to_le_bytes());
        buf[16..20].copy_from_slice(&handle.meta.format.to_le_bytes());
        buf[20..28].copy_from_slice(&handle.meta.usage.to_le_bytes());
        write_exact_raw(side_fd, &buf)?;
        self.sends.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
        let mut buf = [0u8; 28];
        read_exact_raw(side_fd, &mut buf)?;
        self.recvs.fetch_add(1, Ordering::AcqRel);
        Ok(MockAhbHandle {
            tag: u64::from_le_bytes(buf[0..8].try_into().expect("8 bytes")),
            meta: AhbBufferMeta {
                width: u32::from_le_bytes(buf[8..12].try_into().expect("4 bytes")),
                height: u32::from_le_bytes(buf[12..16].try_into().expect("4 bytes")),
                format: u32::from_le_bytes(buf[16..20].try_into().expect("4 bytes")),
                usage: u64::from_le_bytes(buf[20..28].try_into().expect("8 bytes")),
            },
        })
    }
}

pub(crate) fn write_exact_raw(fd: RawFd, buf: &[u8]) -> io::Result<()> {
    let mut off = 0usize;
    while off < buf.len() {
        // SAFETY: `fd` is an open socket and `&buf[off..]` is readable.
        let rc = unsafe { libc::write(fd, buf[off..].as_ptr().cast(), buf.len() - off) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Greater => off += rc as usize,
            std::cmp::Ordering::Equal => {
                return Err(io::Error::new(io::ErrorKind::WriteZero, "eof"));
            }
            std::cmp::Ordering::Less => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

fn read_exact_raw(fd: RawFd, buf: &mut [u8]) -> io::Result<()> {
    let mut off = 0usize;
    while off < buf.len() {
        // SAFETY: `fd` is an open socket and `&mut buf[off..]` is writable.
        let rc = unsafe { libc::read(fd, buf[off..].as_mut_ptr().cast(), buf.len() - off) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Greater => off += rc as usize,
            std::cmp::Ordering::Equal => {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
            }
            std::cmp::Ordering::Less => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}
