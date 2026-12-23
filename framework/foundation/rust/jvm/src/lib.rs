//! Lightweight Rust foundation JVM support library backing Android/Linux shared-memory byte
//! streams and AF_UNIX sockets via UniFFI 0.33.

#![deny(unsafe_code)]

pub mod bytestream;
pub mod uds;
mod wake;
pub mod zstd_seekable;

uniffi::setup_scaffolding!();

pub use bytestream::{
    NativeSharedReader, NativeSharedWriter, SharedPairFds, SharedReaderParcel, SharedReaderState,
    SharedWriterParcel, SharedWriterState, StreamError, open_shared_byte_stream_pair,
    send_shared_stream_finished,
};
pub use uds::{
    NativePeerCredentials, NativeUnixAddress, NativeUnixNamespace, NativeUnixServerSocket,
    NativeUnixSocket, UnixSocketError,
};
pub use zstd_seekable::{NativeSeekableZstd, SeekableZstdError};
