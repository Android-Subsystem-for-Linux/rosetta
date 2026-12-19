//! Shared Protobuf schema and 4-byte little-endian framed `UnixStream` transport between host
//! `AgentBridge` (`runtime/display/native`) and guest `asl-guest-agent` (`guest/graphics/agent`).

#![forbid(unsafe_code)]

use std::io;

use log::warn;
use prost::Message;
use tokio::net::UnixStream;

pub mod pb {
    include!(concat!(env!("OUT_DIR"), "/asl.display.rs"));
}

/// Default guest-visible path of the host `AgentBridge` Unix stream socket.
pub const DEFAULT_AGENT_SOCKET: &str = "/mnt/asl/run/display/agent";

/// Hard upper bound on a single length-prefixed Protobuf frame (16 MiB).
pub const MAX_AGENT_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Encodes any Protobuf message with its 4-byte little-endian length prefix.
pub fn encode_frame<M: Message>(msg: &M) -> Vec<u8> {
    let body_len = msg.encoded_len();
    let mut buf = Vec::with_capacity(4 + body_len);
    buf.extend_from_slice(&(body_len as u32).to_le_bytes());
    msg.encode(&mut buf).expect("encoding to Vec cannot fail");
    buf
}

/// Incremental non-blocking reader for 4-byte LE length-prefixed frames over a Tokio `UnixStream`.
#[derive(Default)]
pub struct FrameReader {
    len_buf: [u8; 4],
    len_off: usize,
    body: Option<(Vec<u8>, usize)>,
}

impl FrameReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drains all currently readable bytes from `stream`, invoking `on_frame` for each complete
    /// non-empty payload. Returns `false` on EOF, fatal I/O error, or an oversized frame.
    pub fn pump_reads(
        &mut self,
        stream: &UnixStream,
        peer_label: &str,
        mut on_frame: impl FnMut(&[u8]),
    ) -> bool {
        loop {
            if let Some((buf, off)) = self.body.as_mut() {
                match stream.try_read(&mut buf[*off..]) {
                    Ok(0) => return false,
                    Ok(n) => {
                        *off += n;
                        if *off >= buf.len() {
                            let (frame, _) = self.body.take().expect("checked Some");
                            on_frame(&frame);
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                    Err(_) => return false,
                }
            } else {
                match stream.try_read(&mut self.len_buf[self.len_off..]) {
                    Ok(0) => return false,
                    Ok(n) => {
                        self.len_off += n;
                        if self.len_off >= 4 {
                            self.len_off = 0;
                            let body_len = u32::from_le_bytes(self.len_buf) as usize;
                            if body_len > MAX_AGENT_FRAME_BYTES {
                                warn!("{peer_label} rejecting oversized frame ({body_len} bytes)");
                                return false;
                            }
                            if body_len == 0 {
                                continue;
                            }
                            self.body = Some((vec![0u8; body_len], 0));
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => return true,
                    Err(_) => return false,
                }
            }
        }
    }
}

/// Outcome of one non-blocking write attempt on [`FrameWriter`].
pub enum WriteStep<T> {
    Pending,
    Finished(T),
    Closed,
}

/// Incremental non-blocking writer for a single length-prefixed frame with optional caller metadata.
pub struct FrameWriter<T = ()> {
    pending: Option<(Vec<u8>, usize, T)>,
}

impl<T> Default for FrameWriter<T> {
    fn default() -> Self {
        Self { pending: None }
    }
}

impl<T> FrameWriter<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_busy(&self) -> bool {
        self.pending.is_some()
    }

    pub fn enqueue(&mut self, bytes: Vec<u8>, meta: T) {
        debug_assert!(self.pending.is_none());
        self.pending = Some((bytes, 0, meta));
    }

    /// Attempts to advance the active write on `stream`.
    pub fn try_write(&mut self, stream: &UnixStream) -> WriteStep<T> {
        let Some((bytes, off, _)) = self.pending.as_mut() else {
            return WriteStep::Pending;
        };
        match stream.try_write(&bytes[*off..]) {
            Ok(0) => WriteStep::Closed,
            Ok(n) => {
                *off += n;
                if *off >= bytes.len() {
                    let (_, _, meta) = self.pending.take().expect("checked Some");
                    WriteStep::Finished(meta)
                } else {
                    WriteStep::Pending
                }
            }
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => WriteStep::Pending,
            Err(_) => WriteStep::Closed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_frame_prefixes_le_length() {
        let msg = pb::HostToGuest {
            payload: Some(pb::host_to_guest::Payload::ImeOcclusion(pb::ImeOcclusion {
                bottom_fraction: 0.25,
            })),
        };
        let encoded = encode_frame(&msg);
        let len = u32::from_le_bytes(encoded[..4].try_into().unwrap()) as usize;
        assert_eq!(len, encoded.len() - 4);
        assert_eq!(pb::HostToGuest::decode(&encoded[4..]).unwrap(), msg);
    }
}
