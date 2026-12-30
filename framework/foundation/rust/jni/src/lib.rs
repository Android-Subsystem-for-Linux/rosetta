//! Lightweight Rust foundation JNI support library backing Android/Linux shared-memory byte
//! streams and AF_UNIX sockets via UniFFI 0.33.

#![deny(unsafe_code)]

pub mod bytestream;
pub mod elf_inspect;
pub mod erofs;
mod fd_slice;
pub mod uds;
mod wake;
pub mod zip_inspect;

uniffi::setup_scaffolding!();

pub use bytestream::{
    NativeSharedReader, NativeSharedWriter, SharedPairFds, SharedReaderParcel, SharedReaderState,
    SharedWriterParcel, SharedWriterState, StreamError, open_shared_byte_stream_pair,
    send_shared_stream_finished,
};
pub use elf_inspect::{
    ElfInspectError, NativeElf64SharedLibraryInfo, inspect_elf64_shared_library,
};
pub use erofs::{
    ErofsDirEntry, ErofsEntryStat, ErofsEntryType, ErofsError, ErofsFileExtent, NativeErofsArchive,
    NativeErofsFile,
};
pub use uds::{
    NativePeerCredentials, NativeUnixAddress, NativeUnixNamespace, NativeUnixServerSocket,
    NativeUnixSocket, UnixSocketError,
};
pub use zip_inspect::{
    NativeApkErofsLocation, NativeErofsPayloadRange, ZipInspectError, locate_apk_erofs_payload,
    locate_elf_erofs_payload, scan_apk_erofs_entries, verify_zip_no_symlinks,
};
