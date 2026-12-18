//! Consumer endpoint for the shared-memory byte stream.

use std::os::fd::{AsFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::wake::WakeEvent;

use super::{
    ControlKind, MmapGuard, StreamControl, StreamError, adopt_raw_fd, recv_control_frame,
    send_control_frame, validate_geometry,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SharedReaderState {
    pub capacity: u32,
    pub slot_bytes: u32,
    pub slot_offset: u32,
    pub slot_size: u32,
    pub consumed: u32,
    pub finished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SharedReaderParcel {
    pub memory_fd: i32,
    pub control_fd: i32,
    pub state: SharedReaderState,
}

struct ActiveReader {
    memory_fd: OwnedFd,
    control_fd: OwnedFd,
    mapping: MmapGuard,
    state: SharedReaderState,
}

#[derive(uniffi::Object)]
pub struct NativeSharedReader {
    wake: WakeEvent,
    closed: AtomicBool,
    inner: Mutex<Option<ActiveReader>>,
}

#[uniffi::export]
impl NativeSharedReader {
    /// Adopts ownership of `memory_fd` and `control_fd`, validates `state`, and maps the shared
    /// ring read-only.
    #[uniffi::constructor]
    pub fn open(
        memory_fd: i32,
        control_fd: i32,
        state: SharedReaderState,
    ) -> Result<Arc<Self>, StreamError> {
        let memory = adopt_raw_fd(memory_fd, "memory")?;
        let control = adopt_raw_fd(control_fd, "control")?;
        validate_reader_state(&state)?;
        let mapping = MmapGuard::map(&memory, state.capacity, false)?;
        let wake = WakeEvent::new().map_err(|e| StreamError::Io {
            detail: format!("eventfd failed: {e}"),
        })?;
        Ok(Arc::new(Self {
            wake,
            closed: AtomicBool::new(false),
            inner: Mutex::new(Some(ActiveReader {
                memory_fd: memory,
                control_fd: control,
                mapping,
                state,
            })),
        }))
    }

    /// Reads bytes directly into `dst` (zero-copy from the mapped ring into a direct `ByteBuffer`).
    /// Returns the byte count (`> 0`), `0` if `dst` is empty, or `-1` on clean EOF.
    pub fn read_into(&self, dst: &mut [u8]) -> Result<i32, StreamError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.read_locked(&mut guard, dst);
        if self.closed.load(Ordering::Acquire) {
            // Deterministically munmap and close FDs as soon as an interrupted read exits.
            guard.take();
        }
        result
    }

    /// Exports current protocol state and FDs for `Parcelable.writeToParcel`.
    /// Fails with `StreamError::Busy` if a read is concurrently blocked on another thread.
    pub fn export_for_parcel(
        &self,
        take_ownership: bool,
    ) -> Result<SharedReaderParcel, StreamError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        let mut guard = match self.inner.try_lock() {
            Ok(g) => g,
            Err(std::sync::TryLockError::WouldBlock) => return Err(StreamError::Busy),
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
        };
        if self.closed.load(Ordering::Acquire) {
            guard.take();
            return Err(StreamError::Closed);
        }
        if take_ownership {
            self.closed.store(true, Ordering::Release);
            let active = guard.take().ok_or(StreamError::Closed)?;
            // `active.mapping` drops immediately here (`munmap`) before returning raw FDs.
            let ActiveReader {
                memory_fd,
                control_fd,
                mapping,
                state,
            } = active;
            drop(mapping);
            Ok(SharedReaderParcel {
                memory_fd: memory_fd.into_raw_fd(),
                control_fd: control_fd.into_raw_fd(),
                state,
            })
        } else {
            let active = guard.as_ref().ok_or(StreamError::Closed)?;
            let mem_dup = rustix::io::fcntl_dupfd_cloexec(&active.memory_fd, 0).map_err(|e| {
                StreamError::Io {
                    detail: format!("dup memory_fd failed: {e}"),
                }
            })?;
            let ctrl_dup = rustix::io::fcntl_dupfd_cloexec(&active.control_fd, 0).map_err(|e| {
                StreamError::Io {
                    detail: format!("dup control_fd failed: {e}"),
                }
            })?;
            Ok(SharedReaderParcel {
                memory_fd: mem_dup.into_raw_fd(),
                control_fd: ctrl_dup.into_raw_fd(),
                state: active.state,
            })
        }
    }

    /// Lock-free wakeup + deterministic munmap/close when idle (never shuts down shared socket).
    pub fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        self.wake.notify();
        if let Ok(mut guard) = self.inner.try_lock() {
            guard.take();
        }
    }
}

impl NativeSharedReader {
    fn read_locked(
        &self,
        guard: &mut Option<ActiveReader>,
        dst: &mut [u8],
    ) -> Result<i32, StreamError> {
        let active = guard.as_mut().ok_or(StreamError::Closed)?;
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        if dst.is_empty() {
            return Ok(0);
        }
        if active.state.finished {
            return Ok(-1);
        }
        if active.state.consumed == active.state.slot_size && !self.next_slot(active)? {
            return Ok(-1);
        }

        let available = (active.state.slot_size - active.state.consumed) as usize;
        let count = dst.len().min(available);
        let start = (active.state.slot_offset + active.state.consumed) as usize;
        active.mapping.copy_out(start, &mut dst[..count]);
        active.state.consumed += count as u32;

        if active.state.consumed == active.state.slot_size {
            let ack = StreamControl {
                kind: Some(ControlKind::Consumed(true)),
            };
            // A fast writer may have already sent `Finished` and closed its control FD. Ignore
            // BrokenPipe on `Consumed` so the next `read_into` still drains `Finished` (or reports
            // unexpected EOF if no `Finished` frame was queued).
            match send_control_frame(active.control_fd.as_fd(), &ack, &self.wake, &self.closed) {
                Ok(()) | Err(StreamError::BrokenPipe { .. }) => {}
                Err(err) => return Err(err),
            }
            active.state.slot_offset =
                (active.state.slot_offset + active.state.slot_bytes) % active.state.capacity;
            active.state.slot_size = 0;
            active.state.consumed = 0;
        }
        Ok(count as i32)
    }

    fn next_slot(&self, active: &mut ActiveReader) -> Result<bool, StreamError> {
        let frame = recv_control_frame(active.control_fd.as_fd(), &self.wake, &self.closed)?
            .ok_or_else(|| StreamError::Io {
                detail: "Shared byte stream closed before its terminal frame".into(),
            })?;
        match frame.kind {
            Some(ControlKind::ReadyBytes(n)) => {
                if n == 0 || n > active.state.slot_bytes {
                    return Err(StreamError::Protocol {
                        detail: format!(
                            "invalid shared byte stream slot size {n} (slot_bytes={})",
                            active.state.slot_bytes
                        ),
                    });
                }
                active.state.slot_size = n;
                active.state.consumed = 0;
                Ok(true)
            }
            Some(ControlKind::Finished(err)) => {
                if !err.is_empty() {
                    return Err(StreamError::Remote { detail: err });
                }
                active.state.finished = true;
                active.state.slot_size = 0;
                active.state.consumed = 0;
                Ok(false)
            }
            other => Err(StreamError::Protocol {
                detail: format!("unexpected shared byte stream control frame {other:?}"),
            }),
        }
    }
}

pub(crate) fn validate_reader_state(state: &SharedReaderState) -> Result<(), StreamError> {
    validate_geometry(state.capacity, state.slot_bytes)?;
    if state.slot_offset >= state.capacity || !state.slot_offset.is_multiple_of(state.slot_bytes) {
        return Err(StreamError::InvalidState {
            detail: format!(
                "invalid slot_offset={} for capacity={} slot_bytes={}",
                state.slot_offset, state.capacity, state.slot_bytes
            ),
        });
    }
    if state.slot_size > state.slot_bytes || state.consumed > state.slot_size {
        return Err(StreamError::InvalidState {
            detail: format!(
                "invalid slot cursor consumed={} slot_size={} slot_bytes={}",
                state.consumed, state.slot_size, state.slot_bytes
            ),
        });
    }
    if state.finished && state.consumed != state.slot_size {
        return Err(StreamError::InvalidState {
            detail: "finished reader cannot have unread slot bytes".into(),
        });
    }
    Ok(())
}
