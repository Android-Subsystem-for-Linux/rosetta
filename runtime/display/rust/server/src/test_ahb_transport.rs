//! Shared mock `AhbTransport` for host unit tests across `imported_ahb`, `exported_ahb`, and `kms`.

use std::io;
use std::os::fd::RawFd;

use asl_media::ahb_pool::{AhbBufferMeta, AhbTransport};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MockHandle(pub(crate) u64);

pub(crate) struct MockTransport {
    width: u32,
    height: u32,
    format: u32,
}

impl MockTransport {
    pub(crate) fn new(width: u32, height: u32, format: u32) -> Self {
        Self {
            width,
            height,
            format,
        }
    }
}

impl AhbTransport for MockTransport {
    type Handle = MockHandle;

    fn describe(&self, _handle: &Self::Handle) -> AhbBufferMeta {
        AhbBufferMeta {
            width: self.width,
            height: self.height,
            format: self.format,
            usage: 0,
        }
    }

    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
        let bytes = handle.0.to_le_bytes();
        // SAFETY: `side_fd` is an open connected Unix stream socket.
        let rc = unsafe { libc::send(side_fd, bytes.as_ptr().cast(), bytes.len(), 0) };
        if rc == bytes.len() as isize {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
        let mut bytes = [0u8; 8];
        let mut off = 0usize;
        while off < bytes.len() {
            // SAFETY: `side_fd` is an open connected Unix stream socket.
            let rc = unsafe {
                libc::recv(
                    side_fd,
                    bytes[off..].as_mut_ptr().cast(),
                    bytes.len() - off,
                    0,
                )
            };
            if rc <= 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "eof"));
            }
            off += rc as usize;
        }
        Ok(MockHandle(u64::from_le_bytes(bytes)))
    }
}
