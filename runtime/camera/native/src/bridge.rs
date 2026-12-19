//! Coroutine-native command bridge between Rust's `CameraServer` and Kotlin's `CameraSessionHost`,
//! backed by [`asl_media::command_bridge::CommandBridge`].

use asl_media::command_bridge::CommandBridge;

use crate::protocol::LINUX_EIO;

/// Lifecycle command emitted by Rust to Kotlin's CameraX host actor.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
pub enum NativeCameraCommand {
    /// Start CameraX capture for `(camera_index, mode)` at `(width, height, fps)`.
    /// For `CAM_STREAM_MODE_HW_AHB`, `surface_window` is the non-zero `ANativeWindow*` pointer
    /// borrowed from Rust's `MediaImageReader`; for `CAM_STREAM_MODE_CPU_MEMFD` it is `0`.
    StartStream {
        request_id: u64,
        camera_index: u32,
        mode: u32,
        width: u32,
        height: u32,
        fps: u32,
        surface_window: u64,
    },
    /// Stop CameraX capture for `(camera_index, mode)` immediately so the hardware camera closes.
    StopStream {
        request_id: u64,
        camera_index: u32,
        mode: u32,
    },
}

/// Async request/reply bridge driving Kotlin's `CameraSessionHost`.
pub struct CameraCommandBridge(CommandBridge<NativeCameraCommand, i32>);

impl Default for CameraCommandBridge {
    fn default() -> Self {
        Self::new()
    }
}

impl CameraCommandBridge {
    pub fn new() -> Self {
        Self(CommandBridge::new())
    }

    /// Sends one command and suspends until Kotlin replies with a status (`0` or `-errno`).
    pub async fn request(&self, make_cmd: impl FnOnce(u64) -> NativeCameraCommand) -> i32 {
        self.0.request(make_cmd).await.unwrap_or(-LINUX_EIO)
    }

    /// Completes a pending command with `status` (`0` = OK, negative Linux errno on failure).
    pub fn complete(&self, request_id: u64, status: i32) {
        self.0.complete(request_id, status);
    }

    /// Suspends until the next command is queued, returning `None` after [`Self::close`].
    pub async fn next(&self) -> Option<NativeCameraCommand> {
        self.0.next().await
    }

    /// Closes the command channel and fails all pending waiters immediately with `-EIO`.
    pub fn close(&self) {
        self.0.close();
    }
}
