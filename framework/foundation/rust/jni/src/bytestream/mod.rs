//! Shared-memory ring byte stream backed by a `memfd` ring and an `AF_UNIX` `SOCK_SEQPACKET`
//! control socket carrying `asl.hosted.StreamControl` frames.

mod reader;
mod writer;

#[cfg(test)]
mod tests;

use std::os::fd::{AsFd, BorrowedFd, FromRawFd, IntoRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use asl_foundation::sync::{lock_unpoison, try_lock_unpoison};
use prost::Message;
use rustix::fs::{MemfdFlags, fstat, ftruncate, memfd_create};
use rustix::io::Errno;
use rustix::mm::{MapFlags, ProtFlags, mmap, munmap};
use rustix::net::{
    AddressFamily, RecvFlags, SendFlags, SocketFlags, SocketType, recv, send, socketpair,
};
use thiserror::Error;

use crate::wake::{WaitOutcome, WakeEvent};

pub use reader::{NativeSharedReader, SharedReaderParcel, SharedReaderState};
pub use writer::{NativeSharedWriter, SharedWriterParcel, SharedWriterState};

pub mod proto {
    #![allow(clippy::all)]
    include!(concat!(env!("OUT_DIR"), "/asl.hosted.rs"));
}

pub(crate) use proto::StreamControl;
pub(crate) use proto::stream_control::Kind as ControlKind;

pub(crate) const MAX_CONTROL_FRAME_BYTES: usize = 4096;

#[derive(Debug, Error, uniffi::Error)]
pub enum StreamError {
    #[error("Shared byte stream is closed")]
    Closed,
    #[error("Shared byte stream is busy with active I/O")]
    Busy,
    #[error("Invalid shared byte stream state: {detail}")]
    InvalidState { detail: String },
    #[error("Broken pipe on shared byte stream: {detail}")]
    BrokenPipe { detail: String },
    #[error("{detail}")]
    Remote { detail: String },
    #[error("Shared byte stream protocol error: {detail}")]
    Protocol { detail: String },
    #[error("Shared byte stream I/O error: {detail}")]
    Io { detail: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SharedPairFds {
    pub reader_memory_fd: i32,
    pub reader_control_fd: i32,
    pub writer_memory_fd: i32,
    pub writer_control_fd: i32,
    pub capacity: u32,
    pub slot_bytes: u32,
}

/// Creates a connected `(reader, writer)` descriptor pair backed by an anonymous `memfd` ring and
/// an `AF_UNIX` `SOCK_SEQPACKET` control socket pair.
#[uniffi::export]
pub fn open_shared_byte_stream_pair(
    capacity: u32,
    slot_bytes: u32,
) -> Result<SharedPairFds, StreamError> {
    validate_geometry(capacity, slot_bytes)?;
    let writer_memory =
        memfd_create(c"asl-byte-stream", MemfdFlags::CLOEXEC).map_err(|e| StreamError::Io {
            detail: format!("memfd_create failed: {e}"),
        })?;
    ftruncate(&writer_memory, u64::from(capacity)).map_err(|e| StreamError::Io {
        detail: format!("ftruncate({capacity}) failed: {e}"),
    })?;
    let reader_memory = dup_stream_fd(&writer_memory, "memfd")?;
    let (writer_control, reader_control) = socketpair(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        SocketFlags::CLOEXEC,
        None,
    )
    .map_err(|e| StreamError::Io {
        detail: format!("socketpair(SOCK_SEQPACKET) failed: {e}"),
    })?;
    Ok(SharedPairFds {
        reader_memory_fd: reader_memory.into_raw_fd(),
        reader_control_fd: reader_control.into_raw_fd(),
        writer_memory_fd: writer_memory.into_raw_fd(),
        writer_control_fd: writer_control.into_raw_fd(),
        capacity,
        slot_bytes,
    })
}

/// Sends a single `Finished` control frame directly on a borrowed SEQPACKET `control_fd` when a
/// writer closes or fails before ever mapping the ring. Non-blocking so a stalled reader can never
/// deadlock close/finish paths that hold no external wakeup handle.
#[uniffi::export]
#[allow(
    unsafe_code,
    reason = "Borrow raw control FD across UniFFI boundary for synchronous non-blocking send"
)]
pub fn send_shared_stream_finished(
    control_fd: i32,
    error: Option<String>,
) -> Result<(), StreamError> {
    if control_fd < 0 {
        return Err(StreamError::InvalidState {
            detail: format!("negative control fd {control_fd}"),
        });
    }
    // SAFETY: Caller guarantees `control_fd` remains a live descriptor for the duration of this
    // synchronous call and retains ownership of it.
    let borrowed = unsafe { BorrowedFd::borrow_raw(control_fd) };
    let frame = StreamControl {
        kind: Some(ControlKind::Finished(error.unwrap_or_default())),
    };
    try_send_control_frame(borrowed, &frame)
}

pub(crate) struct ActiveStream<S> {
    pub(crate) memory_fd: OwnedFd,
    pub(crate) control_fd: OwnedFd,
    pub(crate) mapping: MmapGuard,
    pub(crate) state: S,
}

/// Shared lifecycle, parcel export, and deterministic munmap/FD teardown for reader and writer.
pub(crate) struct StreamCore<S> {
    wake: WakeEvent,
    closed: AtomicBool,
    inner: Mutex<Option<ActiveStream<S>>>,
}

impl<S: Copy> StreamCore<S> {
    pub(crate) fn open(
        memory_fd: i32,
        control_fd: i32,
        capacity: u32,
        writable: bool,
        state: S,
        validate: impl FnOnce(&S) -> Result<(), StreamError>,
    ) -> Result<Self, StreamError> {
        let memory = adopt_raw_fd(memory_fd, "memory")?;
        let control = adopt_raw_fd(control_fd, "control")?;
        validate(&state)?;
        let mapping = MmapGuard::map(&memory, capacity, writable)?;
        let wake = WakeEvent::new().map_err(|e| StreamError::Io {
            detail: format!("eventfd failed: {e}"),
        })?;
        Ok(Self {
            wake,
            closed: AtomicBool::new(false),
            inner: Mutex::new(Some(ActiveStream {
                memory_fd: memory,
                control_fd: control,
                mapping,
                state,
            })),
        })
    }

    pub(crate) fn with_active<T>(
        &self,
        f: impl FnOnce(&mut ActiveStream<S>, &WakeEvent, &AtomicBool) -> Result<T, StreamError>,
    ) -> Result<T, StreamError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        let mut guard = lock_unpoison(&self.inner);
        let result = match guard.as_mut() {
            Some(active) if !self.closed.load(Ordering::Acquire) => {
                f(active, &self.wake, &self.closed)
            }
            _ => Err(StreamError::Closed),
        };
        if self.closed.load(Ordering::Acquire) {
            // Deterministically munmap and close FDs as soon as an interrupted I/O exits.
            guard.take();
        }
        result
    }

    pub(crate) fn export_for_parcel(
        &self,
        take_ownership: bool,
    ) -> Result<(i32, i32, S), StreamError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        let mut guard = try_lock_unpoison(&self.inner).ok_or(StreamError::Busy)?;
        if self.closed.load(Ordering::Acquire) {
            guard.take();
            return Err(StreamError::Closed);
        }
        if take_ownership {
            self.closed.store(true, Ordering::Release);
            let ActiveStream {
                memory_fd,
                control_fd,
                mapping,
                state,
            } = guard.take().ok_or(StreamError::Closed)?;
            // Drop mapping (`munmap`) immediately before returning raw FDs.
            drop(mapping);
            Ok((memory_fd.into_raw_fd(), control_fd.into_raw_fd(), state))
        } else {
            let active = guard.as_ref().ok_or(StreamError::Closed)?;
            let mem_dup = dup_stream_fd(&active.memory_fd, "memory_fd")?;
            let ctrl_dup = dup_stream_fd(&active.control_fd, "control_fd")?;
            Ok((mem_dup.into_raw_fd(), ctrl_dup.into_raw_fd(), active.state))
        }
    }

    pub(crate) fn shutdown(&self, before_close: impl FnOnce(&mut ActiveStream<S>)) {
        if !self.closed.load(Ordering::Acquire)
            && let Some(mut guard) = try_lock_unpoison(&self.inner)
        {
            if !self.closed.load(Ordering::Acquire)
                && let Some(active) = guard.as_mut()
            {
                before_close(active);
            }
            self.closed.store(true, Ordering::Release);
            self.wake.notify();
            guard.take();
            return;
        }
        self.closed.store(true, Ordering::Release);
        self.wake.notify();
        if let Some(mut guard) = try_lock_unpoison(&self.inner) {
            guard.take();
        }
    }
}

pub(crate) fn validate_geometry(capacity: u32, slot_bytes: u32) -> Result<u32, StreamError> {
    if slot_bytes == 0 || capacity < slot_bytes || !capacity.is_multiple_of(slot_bytes) {
        return Err(StreamError::InvalidState {
            detail: format!("invalid ring geometry capacity={capacity} slot_bytes={slot_bytes}"),
        });
    }
    Ok(capacity / slot_bytes)
}

pub(crate) fn validate_slot_offset(
    capacity: u32,
    slot_bytes: u32,
    slot_offset: u32,
) -> Result<u32, StreamError> {
    let slot_count = validate_geometry(capacity, slot_bytes)?;
    if slot_offset >= capacity || !slot_offset.is_multiple_of(slot_bytes) {
        return Err(StreamError::InvalidState {
            detail: format!(
                "invalid slot_offset={slot_offset} for capacity={capacity} slot_bytes={slot_bytes}"
            ),
        });
    }
    Ok(slot_count)
}

#[allow(
    unsafe_code,
    reason = "Adopt ownership of a detached raw FD transferred from ParcelFileDescriptor.detachFd"
)]
pub(crate) fn adopt_raw_fd(raw_fd: i32, label: &str) -> Result<OwnedFd, StreamError> {
    if raw_fd < 0 {
        return Err(StreamError::InvalidState {
            detail: format!("negative {label} fd {raw_fd}"),
        });
    }
    // SAFETY: Caller detached ownership of `raw_fd` (e.g., via `ParcelFileDescriptor.detachFd`)
    // and transfers exclusive ownership to this `OwnedFd`.
    let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    rustix::io::fcntl_setfd(&fd, rustix::io::FdFlags::CLOEXEC).map_err(|e| StreamError::Io {
        detail: format!("set FD_CLOEXEC on {label} fd {raw_fd}: {e}"),
    })?;
    Ok(fd)
}

fn dup_stream_fd(fd: &OwnedFd, label: &str) -> Result<OwnedFd, StreamError> {
    rustix::io::fcntl_dupfd_cloexec(fd, 0).map_err(|e| StreamError::Io {
        detail: format!("dup {label} failed: {e}"),
    })
}

/// Owned `MAP_SHARED` mapping whose address is never exposed as a Rust slice across FFI.
pub(crate) struct MmapGuard {
    ptr: NonNull<u8>,
    len: usize,
}

// SAFETY: `MmapGuard` owns a process-wide kernel VMA and is exclusively accessed under the
// stream's internal `Mutex`, so moving it across threads is sound.
#[allow(
    unsafe_code,
    reason = "MmapGuard owns a private kernel mapping synchronized by StreamCore's Mutex"
)]
unsafe impl Send for MmapGuard {}

impl MmapGuard {
    #[allow(
        unsafe_code,
        reason = "Map validated memfd descriptor via rustix::mm::mmap with null address"
    )]
    pub(crate) fn map(fd: &OwnedFd, capacity: u32, writable: bool) -> Result<Self, StreamError> {
        let len = capacity as usize;
        let stat = fstat(fd).map_err(|e| StreamError::Io {
            detail: format!("fstat(memory_fd) failed: {e}"),
        })?;
        if stat.st_size < i64::from(capacity) {
            return Err(StreamError::InvalidState {
                detail: format!(
                    "memory_fd size {} is smaller than ring capacity {capacity}",
                    stat.st_size
                ),
            });
        }
        let prot = if writable {
            ProtFlags::READ | ProtFlags::WRITE
        } else {
            ProtFlags::READ
        };
        // SAFETY: `fd` is a valid file descriptor with size >= `len`, `offset == 0`, and
        // `addr == null` lets the kernel choose a fresh non-overlapping mapping.
        let raw = unsafe { mmap(std::ptr::null_mut(), len, prot, MapFlags::SHARED, fd, 0) }
            .map_err(|e| StreamError::Io {
                detail: format!("mmap(len={len}, writable={writable}) failed: {e}"),
            })?;
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or_else(|| StreamError::Io {
            detail: "mmap returned null pointer".into(),
        })?;
        Ok(Self { ptr, len })
    }

    #[allow(
        unsafe_code,
        reason = "Copy out of disjoint ring slot owned by consumer under protocol synchronization"
    )]
    pub(crate) fn copy_out(&self, offset: usize, dst: &mut [u8]) {
        debug_assert!(offset.saturating_add(dst.len()) <= self.len);
        // SAFETY: Ring protocol grants this consumer exclusive read access to `[offset, offset+len)`
        // between receiving `ReadyBytes` and sending `Consumed`, `dst` is a disjoint foreign/Rust
        // buffer, and bounds are verified against `self.len`.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.ptr.as_ptr().add(offset),
                dst.as_mut_ptr(),
                dst.len(),
            );
        }
    }

    #[allow(
        unsafe_code,
        reason = "Copy into disjoint ring slot owned by producer under protocol synchronization"
    )]
    pub(crate) fn copy_in(&self, offset: usize, src: &[u8]) {
        debug_assert!(offset.saturating_add(src.len()) <= self.len);
        // SAFETY: Ring protocol grants this producer exclusive write access to `[offset, offset+len)`
        // while `pending < slot_count`, `src` is a disjoint buffer, and bounds are verified against
        // `self.len`.
        unsafe {
            std::ptr::copy_nonoverlapping(src.as_ptr(), self.ptr.as_ptr().add(offset), src.len());
        }
    }
}

impl Drop for MmapGuard {
    #[allow(
        unsafe_code,
        reason = "Unmap mapping created by MmapGuard::map exactly once on Drop"
    )]
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` came directly from `mmap` in `MmapGuard::map` and are
        // unmapped exactly once here when no references to the mapping exist.
        let _ = unsafe { munmap(self.ptr.as_ptr().cast(), self.len) };
    }
}

fn encode_control_frame(frame: &StreamControl) -> Result<Vec<u8>, StreamError> {
    let bytes = frame.encode_to_vec();
    if bytes.len() > MAX_CONTROL_FRAME_BYTES {
        return Err(StreamError::Protocol {
            detail: format!(
                "control frame length {} exceeds max {MAX_CONTROL_FRAME_BYTES}",
                bytes.len()
            ),
        });
    }
    Ok(bytes)
}

/// Non-blocking single-attempt SEQPACKET send used by close/finish paths that must never deadlock
/// when a stalled peer stops draining its receive queue.
pub(crate) fn try_send_control_frame(
    control_fd: BorrowedFd<'_>,
    frame: &StreamControl,
) -> Result<(), StreamError> {
    let bytes = encode_control_frame(frame)?;
    let flags = SendFlags::DONTWAIT | SendFlags::NOSIGNAL;
    loop {
        match send(control_fd, &bytes, flags) {
            Ok(n) if n == bytes.len() => return Ok(()),
            Ok(n) => {
                return Err(StreamError::Protocol {
                    detail: format!("short SEQPACKET send: {n} != {}", bytes.len()),
                });
            }
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => {
                return Err(StreamError::Io {
                    detail: "send(control) would block: peer control queue full".into(),
                });
            }
            Err(Errno::PIPE | Errno::CONNRESET) => {
                return Err(StreamError::BrokenPipe {
                    detail: "peer closed control socket".into(),
                });
            }
            Err(err) => {
                return Err(StreamError::Io {
                    detail: format!("send(control) failed: {err}"),
                });
            }
        }
    }
}

pub(crate) fn send_control_frame(
    control_fd: BorrowedFd<'_>,
    frame: &StreamControl,
    wake: &WakeEvent,
    closed: &AtomicBool,
) -> Result<(), StreamError> {
    let bytes = encode_control_frame(frame)?;
    let flags = SendFlags::DONTWAIT | SendFlags::NOSIGNAL;
    loop {
        if closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        match send(control_fd, &bytes, flags) {
            Ok(n) if n == bytes.len() => return Ok(()),
            Ok(n) => {
                return Err(StreamError::Protocol {
                    detail: format!("short SEQPACKET send: {n} != {}", bytes.len()),
                });
            }
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => {
                if let WaitOutcome::Woken = wake
                    .wait_fd(control_fd, rustix::event::PollFlags::OUT, None, closed)
                    .map_err(|e| StreamError::Io {
                        detail: format!("poll(control OUT) failed: {e}"),
                    })?
                {
                    return Err(StreamError::Closed);
                }
            }
            Err(Errno::PIPE | Errno::CONNRESET) => {
                return Err(StreamError::BrokenPipe {
                    detail: "peer closed control socket".into(),
                });
            }
            Err(err) => {
                return Err(StreamError::Io {
                    detail: format!("send(control) failed: {err}"),
                });
            }
        }
    }
}

enum RecvStep {
    Frame(StreamControl),
    Eof,
    WouldBlock,
    Reset,
}

fn recv_control_once(control_fd: BorrowedFd<'_>) -> Result<RecvStep, StreamError> {
    let mut buf = [0u8; MAX_CONTROL_FRAME_BYTES];
    loop {
        match recv(control_fd, &mut buf, RecvFlags::DONTWAIT | RecvFlags::TRUNC) {
            Ok((_, 0)) => return Ok(RecvStep::Eof),
            Ok((_, full_len)) if full_len > buf.len() => {
                return Err(StreamError::Protocol {
                    detail: format!(
                        "control frame truncated ({full_len} > {MAX_CONTROL_FRAME_BYTES})"
                    ),
                });
            }
            Ok((copied, _)) => {
                let frame =
                    StreamControl::decode(&buf[..copied]).map_err(|e| StreamError::Protocol {
                        detail: format!("decode StreamControl failed: {e}"),
                    })?;
                return Ok(RecvStep::Frame(frame));
            }
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => return Ok(RecvStep::WouldBlock),
            Err(Errno::CONNRESET) => return Ok(RecvStep::Reset),
            Err(err) => {
                return Err(StreamError::Io {
                    detail: format!("recv(control) failed: {err}"),
                });
            }
        }
    }
}

/// Receives one atomic SEQPACKET control frame. Returns `Ok(None)` on clean peer socket EOF.
pub(crate) fn recv_control_frame(
    control_fd: BorrowedFd<'_>,
    wake: &WakeEvent,
    closed: &AtomicBool,
) -> Result<Option<StreamControl>, StreamError> {
    let mut cleared_reset = false;
    loop {
        if closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        match recv_control_once(control_fd)? {
            RecvStep::Frame(frame) => return Ok(Some(frame)),
            // On Linux AF_UNIX SOCK_SEQPACKET, if the peer closes with unread data in its own
            // receive queue, `sk_err = ECONNRESET` is delivered once before queued packets. Retry
            // once after clearing `sk_err` so any queued `ReadyBytes` / `Finished` frame is read.
            RecvStep::Reset if !cleared_reset => cleared_reset = true,
            RecvStep::Eof | RecvStep::Reset => return Ok(None),
            RecvStep::WouldBlock => {
                if let WaitOutcome::Woken = wake
                    .wait_fd(control_fd, rustix::event::PollFlags::IN, None, closed)
                    .map_err(|e| StreamError::Io {
                        detail: format!("poll(control IN) failed: {e}"),
                    })?
                {
                    return Err(StreamError::Closed);
                }
            }
        }
    }
}

/// Non-blocking receive of one control frame (`Ok(None)` means no frame queued right now;
/// `Err(BrokenPipe)` means peer closed).
pub(crate) fn try_recv_control_frame(
    control_fd: BorrowedFd<'_>,
) -> Result<Option<StreamControl>, StreamError> {
    match recv_control_once(control_fd)? {
        RecvStep::Frame(frame) => Ok(Some(frame)),
        RecvStep::WouldBlock => Ok(None),
        RecvStep::Eof | RecvStep::Reset => Err(StreamError::BrokenPipe {
            detail: "peer closed control socket".into(),
        }),
    }
}

pub(crate) fn drain_control_queue(control_fd: &OwnedFd) {
    let mut scratch = [0u8; 64];
    let fd = control_fd.as_fd();
    while matches!(recv(fd, &mut scratch, RecvFlags::DONTWAIT), Ok((_, n)) if n > 0) {}
}
