//! Producer endpoint for the shared-memory byte stream.

use std::os::fd::{AsFd, IntoRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use crate::wake::WakeEvent;

use super::{
    ControlKind, MmapGuard, StreamControl, StreamError, adopt_raw_fd, drain_control_queue,
    recv_control_frame, send_control_frame, try_recv_control_frame, validate_geometry,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SharedWriterState {
    pub capacity: u32,
    pub slot_bytes: u32,
    pub slot_offset: u32,
    pub pending: u32,
    pub finished: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct SharedWriterParcel {
    pub memory_fd: i32,
    pub control_fd: i32,
    pub state: SharedWriterState,
}

struct ActiveWriter {
    memory_fd: OwnedFd,
    control_fd: OwnedFd,
    mapping: MmapGuard,
    state: SharedWriterState,
    slot_count: u32,
}

#[derive(uniffi::Object)]
pub struct NativeSharedWriter {
    wake: WakeEvent,
    closed: AtomicBool,
    inner: Mutex<Option<ActiveWriter>>,
}

#[uniffi::export]
impl NativeSharedWriter {
    /// Adopts ownership of `memory_fd` and `control_fd`, validates `state`, and maps the shared
    /// ring read-write.
    #[uniffi::constructor]
    pub fn open(
        memory_fd: i32,
        control_fd: i32,
        state: SharedWriterState,
    ) -> Result<Arc<Self>, StreamError> {
        let memory = adopt_raw_fd(memory_fd, "memory")?;
        let control = adopt_raw_fd(control_fd, "control")?;
        let slot_count = validate_writer_state(&state)?;
        let mapping = MmapGuard::map(&memory, state.capacity, true)?;
        let wake = WakeEvent::new().map_err(|e| StreamError::Io {
            detail: format!("eventfd failed: {e}"),
        })?;
        Ok(Arc::new(Self {
            wake,
            closed: AtomicBool::new(false),
            inner: Mutex::new(Some(ActiveWriter {
                memory_fd: memory,
                control_fd: control,
                mapping,
                state,
                slot_count,
            })),
        }))
    }

    /// Writes `src` into shared ring slots (zero-copy from a direct `ByteBuffer`), applying
    /// backpressure when all slots are in flight. Returns total bytes published.
    pub fn write_from(&self, src: &[u8]) -> Result<u32, StreamError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.write_locked(&mut guard, src);
        if self.closed.load(Ordering::Acquire) {
            guard.take();
        }
        result
    }

    /// Publishes the terminal `Finished` frame (empty string for EOF, non-empty for error).
    /// Idempotent once finished.
    pub fn finish(&self, error: Option<String>) -> Result<(), StreamError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let result = self.finish_locked(&mut guard, error);
        if self.closed.load(Ordering::Acquire) {
            guard.take();
        }
        result
    }

    /// Exports current protocol state and FDs for `Parcelable.writeToParcel`.
    /// Fails with `StreamError::Busy` if a write/finish is concurrently blocked on another thread.
    pub fn export_for_parcel(
        &self,
        take_ownership: bool,
    ) -> Result<SharedWriterParcel, StreamError> {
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
            let ActiveWriter {
                memory_fd,
                control_fd,
                mapping,
                state,
                ..
            } = active;
            drop(mapping);
            Ok(SharedWriterParcel {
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
            Ok(SharedWriterParcel {
                memory_fd: mem_dup.into_raw_fd(),
                control_fd: ctrl_dup.into_raw_fd(),
                state: active.state,
            })
        }
    }

    /// Closes the writer. When `send_eof` is true and no terminal frame has been sent yet, sends a
    /// normal `Finished("")` frame before draining unread `Consumed` acks and releasing resources.
    pub fn shutdown(&self, send_eof: bool) {
        if send_eof
            && !self.closed.load(Ordering::Acquire)
            && let Ok(mut guard) = self.inner.try_lock()
            && let Some(active) = guard.as_mut()
        {
            if !active.state.finished {
                let frame = StreamControl {
                    kind: Some(ControlKind::Finished(String::new())),
                };
                let _ =
                    send_control_frame(active.control_fd.as_fd(), &frame, &self.wake, &self.closed);
                active.state.finished = true;
            }
            drain_control_queue(&active.control_fd);
        }
        self.closed.store(true, Ordering::Release);
        self.wake.notify();
        if let Ok(mut guard) = self.inner.try_lock() {
            if let Some(active) = guard.as_ref() {
                drain_control_queue(&active.control_fd);
            }
            guard.take();
        }
    }
}

impl NativeSharedWriter {
    fn write_locked(
        &self,
        guard: &mut Option<ActiveWriter>,
        src: &[u8],
    ) -> Result<u32, StreamError> {
        let active = guard.as_mut().ok_or(StreamError::Closed)?;
        if self.closed.load(Ordering::Acquire) || active.state.finished {
            return Err(StreamError::Closed);
        }
        if src.is_empty() {
            return Ok(0);
        }

        let mut written = 0usize;
        while written < src.len() {
            Self::drain_ready_acks(active)?;
            while active.state.pending == active.slot_count {
                self.wait_consumed(active)?;
            }
            let chunk = (src.len() - written).min(active.state.slot_bytes as usize);
            active.mapping.copy_in(
                active.state.slot_offset as usize,
                &src[written..written + chunk],
            );
            let ready = StreamControl {
                kind: Some(ControlKind::ReadyBytes(chunk as u32)),
            };
            send_control_frame(active.control_fd.as_fd(), &ready, &self.wake, &self.closed)?;
            active.state.slot_offset =
                (active.state.slot_offset + active.state.slot_bytes) % active.state.capacity;
            active.state.pending += 1;
            written += chunk;
        }
        Ok(written as u32)
    }

    fn finish_locked(
        &self,
        guard: &mut Option<ActiveWriter>,
        error: Option<String>,
    ) -> Result<(), StreamError> {
        let active = guard.as_mut().ok_or(StreamError::Closed)?;
        if self.closed.load(Ordering::Acquire) {
            return Err(StreamError::Closed);
        }
        if active.state.finished {
            return Ok(());
        }
        active.state.finished = true;
        let frame = StreamControl {
            kind: Some(ControlKind::Finished(error.unwrap_or_default())),
        };
        send_control_frame(active.control_fd.as_fd(), &frame, &self.wake, &self.closed)?;
        drain_control_queue(&active.control_fd);
        Ok(())
    }

    fn drain_ready_acks(active: &mut ActiveWriter) -> Result<(), StreamError> {
        while active.state.pending > 0 {
            let Some(frame) = try_recv_control_frame(active.control_fd.as_fd())? else {
                break;
            };
            expect_consumed(&frame)?;
            active.state.pending -= 1;
        }
        Ok(())
    }

    fn wait_consumed(&self, active: &mut ActiveWriter) -> Result<(), StreamError> {
        let frame = recv_control_frame(active.control_fd.as_fd(), &self.wake, &self.closed)?
            .ok_or_else(|| StreamError::BrokenPipe {
                detail: "reader closed shared byte stream".into(),
            })?;
        expect_consumed(&frame)?;
        active.state.pending -= 1;
        Ok(())
    }
}

fn expect_consumed(frame: &StreamControl) -> Result<(), StreamError> {
    match &frame.kind {
        Some(ControlKind::Consumed(true)) => Ok(()),
        other => Err(StreamError::Protocol {
            detail: format!("expected Consumed frame, got {other:?}"),
        }),
    }
}

pub(crate) fn validate_writer_state(state: &SharedWriterState) -> Result<u32, StreamError> {
    let slot_count = validate_geometry(state.capacity, state.slot_bytes)?;
    if state.slot_offset >= state.capacity || !state.slot_offset.is_multiple_of(state.slot_bytes) {
        return Err(StreamError::InvalidState {
            detail: format!(
                "invalid slot_offset={} for capacity={} slot_bytes={}",
                state.slot_offset, state.capacity, state.slot_bytes
            ),
        });
    }
    if state.pending > slot_count {
        return Err(StreamError::InvalidState {
            detail: format!("pending={} exceeds slot_count={slot_count}", state.pending),
        });
    }
    Ok(slot_count)
}
