//! Consumer endpoint for the shared-memory byte stream.

use std::os::fd::AsFd;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crate::wake::WakeEvent;

use super::{
    ActiveStream, ControlKind, StreamControl, StreamCore, StreamError, recv_control_frame,
    send_control_frame, validate_slot_offset,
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

#[derive(uniffi::Object)]
pub struct NativeSharedReader {
    core: StreamCore<SharedReaderState>,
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
        let core = StreamCore::open(
            memory_fd,
            control_fd,
            state.capacity,
            false,
            state,
            validate_reader_state,
        )?;
        Ok(Arc::new(Self { core }))
    }

    /// Reads bytes directly into `dst` (zero-copy from the mapped ring into a direct `ByteBuffer`).
    /// Returns the byte count (`> 0`), `0` if `dst` is empty, or `-1` on clean EOF.
    pub fn read_into(&self, dst: &mut [u8]) -> Result<i32, StreamError> {
        self.core.with_active(|active, wake, closed| {
            if dst.is_empty() {
                return Ok(0);
            }
            if active.state.finished {
                return Ok(-1);
            }
            if active.state.consumed == active.state.slot_size && !next_slot(active, wake, closed)?
            {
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
                // BrokenPipe on `Consumed` so the next `read_into` still drains `Finished`.
                match send_control_frame(active.control_fd.as_fd(), &ack, wake, closed) {
                    Ok(()) | Err(StreamError::BrokenPipe { .. }) => {}
                    Err(err) => return Err(err),
                }
                active.state.slot_offset =
                    (active.state.slot_offset + active.state.slot_bytes) % active.state.capacity;
                active.state.slot_size = 0;
                active.state.consumed = 0;
            }
            Ok(count as i32)
        })
    }

    /// Exports current protocol state and FDs for `Parcelable.writeToParcel`.
    /// Fails with `StreamError::Busy` if a read is concurrently blocked on another thread.
    pub fn export_for_parcel(
        &self,
        take_ownership: bool,
    ) -> Result<SharedReaderParcel, StreamError> {
        let (memory_fd, control_fd, state) = self.core.export_for_parcel(take_ownership)?;
        Ok(SharedReaderParcel {
            memory_fd,
            control_fd,
            state,
        })
    }

    /// Lock-free wakeup + deterministic munmap/close when idle (never shuts down shared socket).
    pub fn shutdown(&self) {
        self.core.shutdown(|_, _, _| {});
    }
}

fn next_slot(
    active: &mut ActiveStream<SharedReaderState>,
    wake: &WakeEvent,
    closed: &AtomicBool,
) -> Result<bool, StreamError> {
    let frame = recv_control_frame(active.control_fd.as_fd(), wake, closed)?.ok_or_else(|| {
        StreamError::Io {
            detail: "Shared byte stream closed before its terminal frame".into(),
        }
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

fn validate_reader_state(state: &SharedReaderState) -> Result<(), StreamError> {
    validate_slot_offset(state.capacity, state.slot_bytes, state.slot_offset)?;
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
