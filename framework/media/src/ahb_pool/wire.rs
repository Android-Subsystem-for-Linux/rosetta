//! Wire framing and timeout-bounded Unix socket helpers for the persistent AHB pool protocol.

use std::ffi::c_int;
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use rustix::pipe::pipe;
use zerocopy::little_endian::{I32, U32, U64};
use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use crate::sync_fence::poll_fd_deadline;

/// Magic header tag (`"AHBP"` = `0x41484250`) framing every side-channel AHB registration.
pub const AHB_SIDE_MAGIC: u32 = 0x4148_4250;

/// Exact byte length of an [`AhbSideHeader`] on the `SOCK_STREAM` side channel.
pub const SIDE_HEADER_LEN: usize = 48;

/// Maximum byte length of a serialized [`AhbCtrlMsg`] on the `SOCK_SEQPACKET` control channel.
pub const MAX_CTRL_MSG_LEN: usize = 64;

/// Exact byte length of a serialized [`AhbReplyMsg`] on the `SOCK_SEQPACKET` control channel.
pub const REPLY_MSG_LEN: usize = 32;

const CTRL_FRAME_LEN: usize = 60;
const CTRL_UNREGISTER_LEN: usize = 32;

const CTRL_TAG_FRAME: u32 = 1;
const CTRL_TAG_UNREGISTER: u32 = 2;
const REPLY_TAG_RELEASE: u32 = 1;
const FLAG_HAS_FENCE: u32 = 1 << 0;

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct SideHeaderWire {
    magic: U32,
    pool_id: U64,
    buf_id: U64,
    reg_seq: U64,
    width: U32,
    height: U32,
    format: U32,
    usage: U64,
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct FrameCtrlWire {
    _tag: U32,
    flags: U32,
    pool_id: U64,
    buf_id: U64,
    reg_seq: U64,
    generation: U64,
    crop: [I32; 4],
    dataspace: I32,
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct UnregisterCtrlWire {
    _tag: U32,
    _reserved: U32,
    pool_id: U64,
    buf_id: U64,
    reg_seq: U64,
}

#[derive(FromBytes, IntoBytes, Immutable, KnownLayout, Unaligned)]
#[repr(C)]
struct ReleaseReplyWire {
    tag: U32,
    flags: U32,
    pool_id: U64,
    buf_id: U64,
    generation: U64,
}

const _: () = assert!(size_of::<SideHeaderWire>() == SIDE_HEADER_LEN);
const _: () = assert!(size_of::<FrameCtrlWire>() == CTRL_FRAME_LEN);
const _: () = assert!(size_of::<UnregisterCtrlWire>() == CTRL_UNREGISTER_LEN);
const _: () = assert!(size_of::<ReleaseReplyWire>() == REPLY_MSG_LEN);
const _: () = assert!(CTRL_FRAME_LEN <= MAX_CTRL_MSG_LEN);
const _: () = assert!(CTRL_UNREGISTER_LEN <= MAX_CTRL_MSG_LEN);

/// Fixed 48-byte header written immediately before `transport.send_handle(side_fd, &handle)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AhbSideHeader {
    pub magic: u32,
    pub pool_id: u64,
    pub buf_id: u64,
    /// Per-peer monotonic registration epoch distinguishing re-registrations of `(pool_id, buf_id)`.
    pub reg_seq: u64,
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub usage: u64,
}

impl AhbSideHeader {
    pub fn encode(&self) -> [u8; SIDE_HEADER_LEN] {
        zerocopy::transmute!(SideHeaderWire {
            magic: U32::new(self.magic),
            pool_id: U64::new(self.pool_id),
            buf_id: U64::new(self.buf_id),
            reg_seq: U64::new(self.reg_seq),
            width: U32::new(self.width),
            height: U32::new(self.height),
            format: U32::new(self.format),
            usage: U64::new(self.usage),
        })
    }

    pub fn decode(bytes: &[u8; SIDE_HEADER_LEN]) -> Self {
        let wire: &SideHeaderWire = zerocopy::transmute_ref!(bytes);
        Self {
            magic: wire.magic.get(),
            pool_id: wire.pool_id.get(),
            buf_id: wire.buf_id.get(),
            reg_seq: wire.reg_seq.get(),
            width: wire.width.get(),
            height: wire.height.get(),
            format: wire.format.get(),
            usage: wire.usage.get(),
        }
    }
}

/// Control-channel message sent from [`super::AhbPoolSender`] to [`super::AhbPoolReceiver`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AhbCtrlMsg {
    Frame {
        pool_id: u64,
        buf_id: u64,
        reg_seq: u64,
        generation: u64,
        crop: [i32; 4],
        dataspace: i32,
        has_acquire_fence: bool,
    },
    Unregister {
        pool_id: u64,
        buf_id: u64,
        reg_seq: u64,
    },
}

impl AhbCtrlMsg {
    pub fn encode(&self, out: &mut [u8; MAX_CTRL_MSG_LEN]) -> usize {
        match *self {
            Self::Frame {
                pool_id,
                buf_id,
                reg_seq,
                generation,
                crop,
                dataspace,
                has_acquire_fence,
            } => {
                let wire = FrameCtrlWire {
                    _tag: U32::new(CTRL_TAG_FRAME),
                    flags: U32::new(if has_acquire_fence { FLAG_HAS_FENCE } else { 0 }),
                    pool_id: U64::new(pool_id),
                    buf_id: U64::new(buf_id),
                    reg_seq: U64::new(reg_seq),
                    generation: U64::new(generation),
                    crop: crop.map(I32::new),
                    dataspace: I32::new(dataspace),
                };
                out[..CTRL_FRAME_LEN].copy_from_slice(wire.as_bytes());
                CTRL_FRAME_LEN
            }
            Self::Unregister {
                pool_id,
                buf_id,
                reg_seq,
            } => {
                let wire = UnregisterCtrlWire {
                    _tag: U32::new(CTRL_TAG_UNREGISTER),
                    _reserved: U32::ZERO,
                    pool_id: U64::new(pool_id),
                    buf_id: U64::new(buf_id),
                    reg_seq: U64::new(reg_seq),
                };
                out[..CTRL_UNREGISTER_LEN].copy_from_slice(wire.as_bytes());
                CTRL_UNREGISTER_LEN
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let Ok((tag, _)) = U32::ref_from_prefix(bytes) else {
            return Err(invalid_data(format!(
                "short AHB ctrl message ({} bytes)",
                bytes.len()
            )));
        };
        match tag.get() {
            CTRL_TAG_FRAME => {
                let wire = FrameCtrlWire::ref_from_bytes(bytes).map_err(|_| {
                    invalid_data(format!("invalid AHB Frame msg size {}", bytes.len()))
                })?;
                Ok(Self::Frame {
                    pool_id: wire.pool_id.get(),
                    buf_id: wire.buf_id.get(),
                    reg_seq: wire.reg_seq.get(),
                    generation: wire.generation.get(),
                    crop: wire.crop.map(I32::get),
                    dataspace: wire.dataspace.get(),
                    has_acquire_fence: (wire.flags.get() & FLAG_HAS_FENCE) != 0,
                })
            }
            CTRL_TAG_UNREGISTER => {
                let wire = UnregisterCtrlWire::ref_from_bytes(bytes).map_err(|_| {
                    invalid_data(format!("invalid AHB Unregister msg size {}", bytes.len()))
                })?;
                Ok(Self::Unregister {
                    pool_id: wire.pool_id.get(),
                    buf_id: wire.buf_id.get(),
                    reg_seq: wire.reg_seq.get(),
                })
            }
            other => Err(invalid_data(format!("unknown AHB ctrl tag {other}"))),
        }
    }
}

/// Reply-channel message sent from [`super::AhbPoolReceiver`] back to [`super::AhbPoolSender`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AhbReplyMsg {
    Release {
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        has_release_fence: bool,
    },
}

impl AhbReplyMsg {
    pub fn encode(&self) -> [u8; REPLY_MSG_LEN] {
        let Self::Release {
            pool_id,
            buf_id,
            generation,
            has_release_fence,
        } = *self;
        zerocopy::transmute!(ReleaseReplyWire {
            tag: U32::new(REPLY_TAG_RELEASE),
            flags: U32::new(if has_release_fence { FLAG_HAS_FENCE } else { 0 }),
            pool_id: U64::new(pool_id),
            buf_id: U64::new(buf_id),
            generation: U64::new(generation),
        })
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let wire = ReleaseReplyWire::ref_from_bytes(bytes)
            .map_err(|_| invalid_data(format!("invalid AHB reply size {}", bytes.len())))?;
        let tag = wire.tag.get();
        if tag != REPLY_TAG_RELEASE {
            return Err(invalid_data(format!("unknown AHB reply tag {tag}")));
        }
        Ok(Self::Release {
            pool_id: wire.pool_id.get(),
            buf_id: wire.buf_id.get(),
            generation: wire.generation.get(),
            has_release_fence: (wire.flags.get() & FLAG_HAS_FENCE) != 0,
        })
    }
}

fn invalid_data(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

pub(crate) fn make_wakeup_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let (r, w) = pipe().map_err(io::Error::from)?;
    let _ = rustix::io::ioctl_fioclex(&r);
    let _ = rustix::io::ioctl_fioclex(&w);
    Ok((r, w))
}

pub(crate) fn shutdown_fd(fd: BorrowedFd<'_>) {
    // SAFETY: `fd` is an open socket descriptor; `SHUT_RDWR` wakes blocked readers/writers.
    unsafe {
        let _ = libc::shutdown(fd.as_raw_fd(), libc::SHUT_RDWR);
    }
}

pub(crate) fn set_socket_timeout(
    raw_fd: RawFd,
    opt_name: c_int,
    timeout: Duration,
) -> io::Result<()> {
    let tv = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: `tv` is a valid initialized `libc::timeval` matching `SO_RCVTIMEO` / `SO_SNDTIMEO`.
    let rc = unsafe {
        libc::setsockopt(
            raw_fd,
            libc::SOL_SOCKET,
            opt_name,
            (&raw const tv).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Sleeps until either `fd` becomes readable (`Ok(true)`) or `wake_fd` is signaled/closed (`Ok(false)`).
pub(crate) fn poll_readable_or_wakeup(
    fd: BorrowedFd<'_>,
    wake_fd: BorrowedFd<'_>,
) -> io::Result<bool> {
    loop {
        let mut pfds = [
            libc::pollfd {
                fd: fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `pfds` is a valid 2-element stack array.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if pfds[1].revents != 0 {
            return Ok(false);
        }
        if pfds[0].revents != 0 {
            return Ok(true);
        }
    }
}

pub(crate) fn write_all_timeout(
    fd: BorrowedFd<'_>,
    buf: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let raw = fd.as_raw_fd();
    let mut off = 0usize;
    while off < buf.len() {
        poll_fd_deadline(fd, libc::POLLOUT, deadline, "side-channel write timed out")?;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        // SAFETY: `raw` is a valid socket and `&buf[off..]` is readable.
        let rc = unsafe {
            libc::send(
                raw,
                buf[off..].as_ptr().cast(),
                buf.len() - off,
                libc::MSG_NOSIGNAL,
            )
        };
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        // SAFETY: `raw` is a valid socket and `&buf[off..]` is readable.
        let rc = unsafe { libc::send(raw, buf[off..].as_ptr().cast(), buf.len() - off, 0) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Greater => off += rc as usize,
            std::cmp::Ordering::Equal => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "side-channel socket closed during write",
                ));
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

/// Reads the first chunk (returning `Ok(None)` on clean EOF before byte 0) and then finishes
/// reading `SIDE_HEADER_LEN` bytes strictly within `timeout` (returning `TimedOut` or
/// `UnexpectedEof` on any partial/stalled header).
pub(crate) fn read_side_header_with_timeout(
    fd: BorrowedFd<'_>,
    timeout: Duration,
) -> io::Result<Option<[u8; SIDE_HEADER_LEN]>> {
    let raw = fd.as_raw_fd();
    let mut buf = [0u8; SIDE_HEADER_LEN];
    let first = loop {
        // SAFETY: `raw` is a valid open socket and `buf` is writable.
        let rc = unsafe { libc::recv(raw, buf.as_mut_ptr().cast(), buf.len(), 0) };
        if rc > 0 {
            break rc as usize;
        }
        if rc == 0 {
            return Ok(None);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    };

    let deadline = Instant::now() + timeout;
    let mut off = first;
    while off < buf.len() {
        poll_fd_deadline(fd, libc::POLLIN, deadline, "side-channel header timed out")?;
        // SAFETY: `raw` is a valid open socket and `&mut buf[off..]` is writable.
        let rc = unsafe { libc::recv(raw, buf[off..].as_mut_ptr().cast(), buf.len() - off, 0) };
        match rc.cmp(&0) {
            std::cmp::Ordering::Greater => off += rc as usize,
            std::cmp::Ordering::Equal => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    format!("truncated side-channel header ({off}/{SIDE_HEADER_LEN} bytes)"),
                ));
            }
            std::cmp::Ordering::Less => {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
        }
    }
    Ok(Some(buf))
}

#[cfg(test)]
mod layout_tests {
    use std::mem::{align_of, offset_of};

    use super::{FrameCtrlWire, ReleaseReplyWire, SideHeaderWire, UnregisterCtrlWire};

    #[test]
    fn wire_structs_have_unaligned_packed_offsets() {
        assert_eq!(align_of::<SideHeaderWire>(), 1);
        assert_eq!(offset_of!(SideHeaderWire, magic), 0);
        assert_eq!(offset_of!(SideHeaderWire, pool_id), 4);
        assert_eq!(offset_of!(SideHeaderWire, buf_id), 12);
        assert_eq!(offset_of!(SideHeaderWire, reg_seq), 20);
        assert_eq!(offset_of!(SideHeaderWire, width), 28);
        assert_eq!(offset_of!(SideHeaderWire, height), 32);
        assert_eq!(offset_of!(SideHeaderWire, format), 36);
        assert_eq!(offset_of!(SideHeaderWire, usage), 40);

        assert_eq!(align_of::<FrameCtrlWire>(), 1);
        assert_eq!(offset_of!(FrameCtrlWire, _tag), 0);
        assert_eq!(offset_of!(FrameCtrlWire, flags), 4);
        assert_eq!(offset_of!(FrameCtrlWire, pool_id), 8);
        assert_eq!(offset_of!(FrameCtrlWire, buf_id), 16);
        assert_eq!(offset_of!(FrameCtrlWire, reg_seq), 24);
        assert_eq!(offset_of!(FrameCtrlWire, generation), 32);
        assert_eq!(offset_of!(FrameCtrlWire, crop), 40);
        assert_eq!(offset_of!(FrameCtrlWire, dataspace), 56);

        assert_eq!(align_of::<UnregisterCtrlWire>(), 1);
        assert_eq!(offset_of!(UnregisterCtrlWire, _tag), 0);
        assert_eq!(offset_of!(UnregisterCtrlWire, _reserved), 4);
        assert_eq!(offset_of!(UnregisterCtrlWire, pool_id), 8);
        assert_eq!(offset_of!(UnregisterCtrlWire, buf_id), 16);
        assert_eq!(offset_of!(UnregisterCtrlWire, reg_seq), 24);

        assert_eq!(align_of::<ReleaseReplyWire>(), 1);
        assert_eq!(offset_of!(ReleaseReplyWire, tag), 0);
        assert_eq!(offset_of!(ReleaseReplyWire, flags), 4);
        assert_eq!(offset_of!(ReleaseReplyWire, pool_id), 8);
        assert_eq!(offset_of!(ReleaseReplyWire, buf_id), 16);
        assert_eq!(offset_of!(ReleaseReplyWire, generation), 24);
    }
}
