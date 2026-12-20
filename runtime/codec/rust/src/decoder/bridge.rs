//! Decoder commands dispatched over [`asl_media::command_bridge::CommandBridge`] from Rust's
//! `CodecServer` to Kotlin's `VideoDecoderHost`.

use crate::protocol::NativeVideoCodec;

#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "android", derive(uniffi::Enum))]
pub enum NativeVideoCommand {
    Create {
        request_id: u64,
        decoder_id: u64,
        codec: NativeVideoCodec,
        width: i32,
        height: i32,
        surface_window: u64,
    },
    FeedInput {
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
    },
    ReleaseOutput {
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
        render: bool,
    },
    Flush {
        request_id: u64,
        decoder_id: u64,
        generation: u64,
    },
    Destroy {
        request_id: u64,
        decoder_id: u64,
    },
}
