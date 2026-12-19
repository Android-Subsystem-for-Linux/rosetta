//! Shared native media primitives for ASL host trades (`CameraTrade`, `CodecTrade`, `Display`):
//! - `sync_fence`: Linux/Android `SYNC_IOC_MERGE` / `SYNC_IOC_FILE_INFO` and bounded fence polling.
//! - `mmap`: RAII `MAP_SHARED` mapping and `F_SEAL_SHRINK | F_SEAL_GROW` `memfd` validation.
//! - `seqpacket`: Blocking and timeout-bounded `AF_UNIX` `SOCK_SEQPACKET` + `SCM_RIGHTS` helpers.
//! - `ahb_pool`: Persistent pooled cross-process `AHardwareBuffer` lease protocol.
//! - `image_reader` (Android): Generalized `AImageReader` / `AImage` RAII wrapper.
//! - `egl_blitter`: Shared GLES3 single-pass blitter (external AHB, CPU NV12/RGBA, FBO AHB pool)
//!   and UV/color transform math.

pub mod ahb_pool;
pub mod async_seqpacket;
pub mod command_bridge;
pub mod egl_blitter;
#[cfg(target_os = "android")]
pub mod image_reader;
pub mod mmap;
pub mod seqpacket;
pub mod sync;
pub mod sync_fence;
