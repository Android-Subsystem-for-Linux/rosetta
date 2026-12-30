//! Persistent pooled cross-process `AHardwareBuffer` lease protocol.
//!
//! Each producer-to-consumer connection uses two Unix domain sockets:
//! - `side_fd` (`SOCK_STREAM`): one-time AHB handle registration framed as
//!   `[48-byte AhbSideHeader (magic = 0x41484250, including reg_seq)]` immediately adjacent to
//!   `AHardwareBuffer_sendHandleToUnixSocket` / `AHardwareBuffer_recvHandleFromUnixSocket`.
//!   Any timeout, bad magic, partial read, or IO error immediately tears down that peer to
//!   guarantee zero stream desynchronization.
//! - `ctrl_fd` (`SOCK_SEQPACKET`): lightweight per-frame lease messages (`Frame`, `Unregister`)
//!   carrying optional `acquire_fence` FDs and reverse `Release` messages carrying optional
//!   `release_fence` FDs.

#[cfg(any(test, feature = "test-support"))]
pub mod mock;
mod receiver;
mod sender;
#[cfg(test)]
mod tests;
mod wire;

use std::io;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

#[cfg(any(test, feature = "test-support"))]
pub use mock::{MockAhbHandle, MockAhbTransport};
pub use receiver::{AhbPoolReceiver, ReceivedAhbFrame};
pub use sender::{AhbLeaseRequest, AhbPoolSender};
pub use wire::{
    AHB_SIDE_MAGIC, AhbCtrlMsg, AhbReplyMsg, AhbSideHeader, MAX_CTRL_MSG_LEN, REPLY_MSG_LEN,
    SIDE_HEADER_LEN,
};

/// Default per-peer maximum number of imported AHB handles cached on [`AhbPoolReceiver`].
pub const MAX_IMPORTED_PER_PEER: usize = 64;

/// Default side-channel and control send I/O timeout before a stalled peer is torn down.
pub const DEFAULT_SIDE_IO_TIMEOUT: Duration = Duration::from_secs(2);

/// Allocates a process-wide monotonically increasing `pool_id` starting at `1`.
pub fn alloc_pool_id() -> u64 {
    static NEXT_POOL_ID: AtomicU64 = AtomicU64::new(1);
    NEXT_POOL_ID.fetch_add(1, Ordering::Relaxed)
}

/// Immutable descriptor metadata accompanying an AHB side-channel registration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AhbBufferMeta {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub usage: u64,
}

/// Per-frame crop rectangle (`[left, top, right, bottom]`) and Android `ADataSpace` metadata.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AhbFrameMeta {
    pub crop: [i32; 4],
    pub dataspace: i32,
}

/// Transport abstraction for sending and receiving hardware buffer handles over a `SOCK_STREAM`
/// side channel (implemented by [`AndroidAhbTransport`] on Android and mock transports in host
/// unit tests).
pub trait AhbTransport: Send + Sync + 'static {
    type Handle: Clone + Send + Sync + 'static;

    fn describe(&self, handle: &Self::Handle) -> AhbBufferMeta;
    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()>;
    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle>;
}

/// Android NDK `AHardwareBuffer` transport backed by `asl_ndk_compat::ahb`.
#[cfg(target_os = "android")]
#[derive(Clone, Copy, Debug, Default)]
pub struct AndroidAhbTransport;

#[cfg(target_os = "android")]
impl AhbTransport for AndroidAhbTransport {
    type Handle = asl_ndk_compat::ahb::OwnedAhb;

    fn describe(&self, handle: &Self::Handle) -> AhbBufferMeta {
        let d = handle.describe();
        AhbBufferMeta {
            width: d.width,
            height: d.height,
            format: d.format,
            usage: d.usage,
        }
    }

    fn send_handle(&self, side_fd: RawFd, handle: &Self::Handle) -> io::Result<()> {
        asl_ndk_compat::ahb::send_handle_to_unix_socket(handle, side_fd)
    }

    fn recv_handle(&self, side_fd: RawFd) -> io::Result<Self::Handle> {
        asl_ndk_compat::ahb::recv_handle_from_unix_socket(side_fd)
    }
}
