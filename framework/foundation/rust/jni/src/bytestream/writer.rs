//! Producer endpoint for the shared-memory byte stream.

use std::os::fd::AsFd;
use std::sync::Arc;

use super::{
    ActiveStream, ControlKind, StreamControl, StreamCore, StreamError, drain_control_queue,
    recv_control_frame, send_control_frame, try_recv_control_frame, try_send_control_frame,
    validate_slot_offset,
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

#[derive(uniffi::Object)]
pub struct NativeSharedWriter {
    pub(super) core: StreamCore<SharedWriterState>,
    slot_count: u32,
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
        let mut slot_count = 0;
        let core = StreamCore::open(memory_fd, control_fd, state.capacity, true, state, |s| {
            slot_count = validate_writer_state(s)?;
            Ok(())
        })?;
        Ok(Arc::new(Self { core, slot_count }))
    }

    /// Writes `src` into shared ring slots (zero-copy from a direct `ByteBuffer`), applying
    /// backpressure when all slots are in flight. Returns total bytes published.
    pub fn write_from(&self, src: &[u8]) -> Result<u32, StreamError> {
        self.core.with_active(|active, wake, closed| {
            if active.state.finished {
                return Err(StreamError::Closed);
            }
            if src.is_empty() {
                return Ok(0);
            }
            let mut written = 0usize;
            while written < src.len() {
                drain_ready_acks(active)?;
                while active.state.pending == self.slot_count {
                    let frame = recv_control_frame(active.control_fd.as_fd(), wake, closed)?
                        .ok_or_else(|| StreamError::BrokenPipe {
                            detail: "reader closed shared byte stream".into(),
                        })?;
                    expect_consumed(&frame)?;
                    active.state.pending -= 1;
                }
                let chunk = (src.len() - written).min(active.state.slot_bytes as usize);
                active.mapping.copy_in(
                    active.state.slot_offset as usize,
                    &src[written..written + chunk],
                );
                let ready = StreamControl {
                    kind: Some(ControlKind::ReadyBytes(chunk as u32)),
                };
                send_control_frame(active.control_fd.as_fd(), &ready, wake, closed)?;
                active.state.slot_offset =
                    (active.state.slot_offset + active.state.slot_bytes) % active.state.capacity;
                active.state.pending += 1;
                written += chunk;
            }
            Ok(written as u32)
        })
    }

    /// Publishes the terminal `Finished` frame (empty string for EOF, non-empty for error).
    /// Idempotent once finished.
    pub fn finish(&self, error: Option<String>) -> Result<(), StreamError> {
        self.core.with_active(|active, wake, closed| {
            if active.state.finished {
                return Ok(());
            }
            active.state.finished = true;
            let frame = StreamControl {
                kind: Some(ControlKind::Finished(error.unwrap_or_default())),
            };
            send_control_frame(active.control_fd.as_fd(), &frame, wake, closed)?;
            drain_control_queue(&active.control_fd);
            Ok(())
        })
    }

    /// Exports current protocol state and FDs for `Parcelable.writeToParcel`.
    /// Fails with `StreamError::Busy` if a write/finish is concurrently blocked on another thread.
    pub fn export_for_parcel(
        &self,
        take_ownership: bool,
    ) -> Result<SharedWriterParcel, StreamError> {
        let (memory_fd, control_fd, state) = self.core.export_for_parcel(take_ownership)?;
        Ok(SharedWriterParcel {
            memory_fd,
            control_fd,
            state,
        })
    }

    /// Closes the writer. When `send_eof` is true and no terminal frame has been sent yet, attempts
    /// a non-blocking `Finished("")` send before draining unread `Consumed` acks and releasing
    /// resources so a stalled reader can never deadlock shutdown.
    pub fn shutdown(&self, send_eof: bool) {
        self.core.shutdown(|active| {
            if send_eof && !active.state.finished {
                let frame = StreamControl {
                    kind: Some(ControlKind::Finished(String::new())),
                };
                let _ = try_send_control_frame(active.control_fd.as_fd(), &frame);
                active.state.finished = true;
            }
            drain_control_queue(&active.control_fd);
        });
    }
}

fn drain_ready_acks(active: &mut ActiveStream<SharedWriterState>) -> Result<(), StreamError> {
    while active.state.pending > 0 {
        let Some(frame) = try_recv_control_frame(active.control_fd.as_fd())? else {
            break;
        };
        expect_consumed(&frame)?;
        active.state.pending -= 1;
    }
    Ok(())
}

fn expect_consumed(frame: &StreamControl) -> Result<(), StreamError> {
    match &frame.kind {
        Some(ControlKind::Consumed(true)) => Ok(()),
        other => Err(StreamError::Protocol {
            detail: format!("expected Consumed frame, got {other:?}"),
        }),
    }
}

fn validate_writer_state(state: &SharedWriterState) -> Result<u32, StreamError> {
    let slot_count = validate_slot_offset(state.capacity, state.slot_bytes, state.slot_offset)?;
    if state.pending > slot_count {
        return Err(StreamError::InvalidState {
            detail: format!("pending={} exceeds slot_count={slot_count}", state.pending),
        });
    }
    Ok(slot_count)
}
