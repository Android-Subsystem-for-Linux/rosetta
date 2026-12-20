//! UniFFI-exported `NativeCodecSession` orchestrating `CodecServer` (`<dataDir>/run/codec/video`),
//! Kotlin `VideoDecoderHost` command bridge, and idle-state notifications for `CodecTrade`.

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use asl_foundation::sync::RwLockUnpoisonExt;
use asl_media::command_bridge::CommandBridge;
use tokio::sync::{Mutex as AsyncMutex, mpsc};

use crate::decoder::bridge::NativeVideoCommand;
use crate::protocol::{
    NativeCodecEvent, NativeVideoCodecCap, NativeVideoEncoderCap, NativeVideoInputMeta,
};
use crate::server::CodecServer;

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CodecError {
    #[error("{reason}")]
    Failed { reason: String },
}

impl CodecError {
    fn msg(reason: impl Into<String>) -> Self {
        Self::Failed {
            reason: reason.into(),
        }
    }
}

#[derive(uniffi::Object)]
pub struct NativeCodecSession {
    server: RwLock<Option<Arc<CodecServer>>>,
    video_bridge: Arc<CommandBridge<NativeVideoCommand, Result<(), String>>>,
    codec_events: AsyncMutex<mpsc::UnboundedReceiver<NativeCodecEvent>>,
}

impl Drop for NativeCodecSession {
    fn drop(&mut self) {
        self.video_bridge.close();
    }
}

impl NativeCodecSession {
    fn server(&self) -> Option<Arc<CodecServer>> {
        self.server.read_unpoison().as_ref().cloned()
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl NativeCodecSession {
    #[uniffi::constructor]
    pub async fn open(
        socket_path: String,
        decoder_caps: Vec<NativeVideoCodecCap>,
        encoder_caps: Vec<NativeVideoEncoderCap>,
    ) -> Result<Arc<Self>, CodecError> {
        crate::init_android_logger();

        let video_bridge = Arc::new(CommandBridge::new());
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        let server = CodecServer::start(
            PathBuf::from(socket_path),
            decoder_caps,
            encoder_caps,
            Arc::clone(&video_bridge),
            events_tx,
        )
        .map_err(CodecError::msg)?;

        Ok(Arc::new(Self {
            server: RwLock::new(Some(Arc::new(server))),
            video_bridge,
            codec_events: AsyncMutex::new(events_rx),
        }))
    }

    /// Returns `true` when zero client connections and zero active codec instances exist.
    pub fn is_idle(&self) -> bool {
        self.server().is_none_or(|srv| srv.is_idle())
    }

    /// Suspends until the server emits the next lifecycle event (e.g. idle state transition), or
    /// returns `None` once shutdown closes the event stream.
    pub async fn next_codec_event(&self) -> Option<NativeCodecEvent> {
        self.codec_events.lock().await.recv().await
    }

    /// Suspends until `CodecServer` dispatches the next decoder command, or returns `None` on close.
    pub async fn next_video_command(&self) -> Option<NativeVideoCommand> {
        self.video_bridge.next().await
    }

    /// Completes a synchronous `Create` / `Flush` / `Destroy` command from `next_video_command()`.
    pub fn video_complete_command(&self, request_id: u64, error: Option<String>) {
        self.video_bridge
            .complete(request_id, error.map_or(Ok(()), Err));
    }

    /// Signals that the Kotlin `VideoDecoderHost` coroutine exited, unblocking pending commands.
    pub fn video_host_closed(&self) {
        self.video_bridge.close();
    }

    /// Zero-copy fill directly into `MediaCodec.getInputBuffer(index)`'s native `DirectByteBuffer`.
    pub fn video_fill_input_buffer(
        &self,
        decoder_id: u64,
        mc_index: i32,
        dst: &mut [u8],
    ) -> Option<NativeVideoInputMeta> {
        self.server()?.fill_input_buffer(decoder_id, mc_index, dst)
    }

    pub fn video_on_input_available(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        if let Some(srv) = self.server() {
            srv.on_input_available(decoder_id, generation, mc_index);
        }
    }

    pub fn video_on_output_available(
        &self,
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
        size: i32,
        pts_us: i64,
        flags: i32,
    ) {
        if let Some(srv) = self.server() {
            srv.on_output_available(decoder_id, generation, mc_index, size, pts_us, flags);
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "UniFFI callback carrying full MediaFormat geometry and color metadata"
    )]
    pub fn video_on_format_changed(
        &self,
        decoder_id: u64,
        generation: u64,
        width: i32,
        height: i32,
        crop_left: i32,
        crop_top: i32,
        crop_width: i32,
        crop_height: i32,
        color_standard: i32,
        color_transfer: i32,
        color_range: i32,
    ) {
        if let Some(srv) = self.server() {
            srv.on_format_changed(
                decoder_id,
                generation,
                width,
                height,
                crop_left,
                crop_top,
                crop_width,
                crop_height,
                color_standard,
                color_transfer,
                color_range,
            );
        }
    }

    #[allow(
        clippy::needless_pass_by_value,
        reason = "UniFFI exported signature takes String by value"
    )]
    pub fn video_on_error(&self, decoder_id: u64, generation: u64, reason: String) {
        if let Some(srv) = self.server() {
            srv.on_error(decoder_id, generation, &reason);
        }
    }

    pub fn video_on_feed_input_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        if let Some(srv) = self.server() {
            srv.on_feed_input_failed(decoder_id, generation, mc_index);
        }
    }

    pub fn video_on_release_output_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        if let Some(srv) = self.server() {
            srv.on_release_output_failed(decoder_id, generation, mc_index);
        }
    }

    pub async fn shutdown(&self) {
        let srv = self.server.write_unpoison().take();
        if let Some(srv) = srv {
            srv.shutdown().await;
        }
        self.video_bridge.close();
    }
}
