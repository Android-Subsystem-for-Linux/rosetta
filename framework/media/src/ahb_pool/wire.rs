//! Wire framing and timeout-bounded Unix socket helpers for the persistent AHB pool protocol.

use std::ffi::c_int;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::time::{Duration, Instant};

use rustix::pipe::pipe;

use crate::sync_fence::poll_fd_deadline;

/// Magic header tag (`"AHBP"` = `0x41484250`) framing every side-channel AHB registration.
pub const AHB_SIDE_MAGIC: u32 = 0x4148_4250;

/// Exact byte length of an [`AhbSideHeader`] on the `SOCK_STREAM` side channel.
pub const SIDE_HEADER_LEN: usize = 48;

/// Maximum byte length of a serialized [`AhbCtrlMsg`] on the `SOCK_SEQPACKET` control channel.
pub const MAX_CTRL_MSG_LEN: usize = 64;

/// Exact byte length of a serialized [`AhbReplyMsg`] on the `SOCK_SEQPACKET` control channel.
pub const REPLY_MSG_LEN: usize = 32;

const CTRL_TAG_FRAME: u32 = 1;
const CTRL_TAG_UNREGISTER: u32 = 2;
const REPLY_TAG_RELEASE: u32 = 1;
const FLAG_HAS_FENCE: u32 = 1 << 0;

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
        let mut out = [0u8; SIDE_HEADER_LEN];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..12].copy_from_slice(&self.pool_id.to_le_bytes());
        out[12..20].copy_from_slice(&self.buf_id.to_le_bytes());
        out[20..28].copy_from_slice(&self.reg_seq.to_le_bytes());
        out[28..32].copy_from_slice(&self.width.to_le_bytes());
        out[32..36].copy_from_slice(&self.height.to_le_bytes());
        out[36..40].copy_from_slice(&self.format.to_le_bytes());
        out[40..48].copy_from_slice(&self.usage.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; SIDE_HEADER_LEN]) -> Self {
        Self {
            magic: u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            pool_id: read_u64_le(&bytes[4..12]),
            buf_id: read_u64_le(&bytes[12..20]),
            reg_seq: read_u64_le(&bytes[20..28]),
            width: u32::from_le_bytes([bytes[28], bytes[29], bytes[30], bytes[31]]),
            height: u32::from_le_bytes([bytes[32], bytes[33], bytes[34], bytes[35]]),
            format: u32::from_le_bytes([bytes[36], bytes[37], bytes[38], bytes[39]]),
            usage: read_u64_le(&bytes[40..48]),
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
                let flags = if has_acquire_fence { FLAG_HAS_FENCE } else { 0 };
                out[0..4].copy_from_slice(&CTRL_TAG_FRAME.to_le_bytes());
                out[4..8].copy_from_slice(&flags.to_le_bytes());
                out[8..16].copy_from_slice(&pool_id.to_le_bytes());
                out[16..24].copy_from_slice(&buf_id.to_le_bytes());
                out[24..32].copy_from_slice(&reg_seq.to_le_bytes());
                out[32..40].copy_from_slice(&generation.to_le_bytes());
                out[40..44].copy_from_slice(&crop[0].to_le_bytes());
                out[44..48].copy_from_slice(&crop[1].to_le_bytes());
                out[48..52].copy_from_slice(&crop[2].to_le_bytes());
                out[52..56].copy_from_slice(&crop[3].to_le_bytes());
                out[56..60].copy_from_slice(&dataspace.to_le_bytes());
                60
            }
            Self::Unregister {
                pool_id,
                buf_id,
                reg_seq,
            } => {
                out[0..4].copy_from_slice(&CTRL_TAG_UNREGISTER.to_le_bytes());
                out[4..8].copy_from_slice(&0u32.to_le_bytes());
                out[8..16].copy_from_slice(&pool_id.to_le_bytes());
                out[16..24].copy_from_slice(&buf_id.to_le_bytes());
                out[24..32].copy_from_slice(&reg_seq.to_le_bytes());
                32
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() < 4 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("short AHB ctrl message ({} bytes)", bytes.len()),
            ));
        }
        let tag = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        match tag {
            CTRL_TAG_FRAME => {
                if bytes.len() != 60 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid AHB Frame msg size {}", bytes.len()),
                    ));
                }
                let flags = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
                Ok(Self::Frame {
                    pool_id: read_u64_le(&bytes[8..16]),
                    buf_id: read_u64_le(&bytes[16..24]),
                    reg_seq: read_u64_le(&bytes[24..32]),
                    generation: read_u64_le(&bytes[32..40]),
                    crop: [
                        read_i32_le(&bytes[40..44]),
                        read_i32_le(&bytes[44..48]),
                        read_i32_le(&bytes[48..52]),
                        read_i32_le(&bytes[52..56]),
                    ],
                    dataspace: read_i32_le(&bytes[56..60]),
                    has_acquire_fence: (flags & FLAG_HAS_FENCE) != 0,
                })
            }
            CTRL_TAG_UNREGISTER => {
                if bytes.len() != 32 {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("invalid AHB Unregister msg size {}", bytes.len()),
                    ));
                }
                Ok(Self::Unregister {
                    pool_id: read_u64_le(&bytes[8..16]),
                    buf_id: read_u64_le(&bytes[16..24]),
                    reg_seq: read_u64_le(&bytes[24..32]),
                })
            }
            other => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown AHB ctrl tag {other}"),
            )),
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
        let flags = if has_release_fence { FLAG_HAS_FENCE } else { 0 };
        let mut out = [0u8; REPLY_MSG_LEN];
        out[0..4].copy_from_slice(&REPLY_TAG_RELEASE.to_le_bytes());
        out[4..8].copy_from_slice(&flags.to_le_bytes());
        out[8..16].copy_from_slice(&pool_id.to_le_bytes());
        out[16..24].copy_from_slice(&buf_id.to_le_bytes());
        out[24..32].copy_from_slice(&generation.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        if bytes.len() != REPLY_MSG_LEN {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid AHB reply size {}", bytes.len()),
            ));
        }
        let tag = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if tag != REPLY_TAG_RELEASE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unknown AHB reply tag {tag}"),
            ));
        }
        let flags = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        Ok(Self::Release {
            pool_id: read_u64_le(&bytes[8..16]),
            buf_id: read_u64_le(&bytes[16..24]),
            generation: read_u64_le(&bytes[24..32]),
            has_release_fence: (flags & FLAG_HAS_FENCE) != 0,
        })
    }
}

fn read_u64_le(s: &[u8]) -> u64 {
    u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
}

fn read_i32_le(s: &[u8]) -> i32 {
    i32::from_le_bytes([s[0], s[1], s[2], s[3]])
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
