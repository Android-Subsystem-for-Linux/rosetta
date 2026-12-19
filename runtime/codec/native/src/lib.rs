//! Standalone Android host hardware video codec service (`CodecTrade`, `libasl.codec.so`).
//!
//! Serves Sentry's `/dev/video32` (V4L2 M2M stateful decoder) and `/dev/video33` (V4L2 M2M
//! hardware encoder) over `<dataDir>/run/codec/video` (`AF_UNIX` + `SOCK_SEQPACKET`), sharing a
//! single local `OwnedAImage` frame store and cross-process persistent `AHardwareBuffer` pool
//! sender/receiver so decode -> encode and decode -> display run zero-copy.

pub mod ahb_inbox;
pub mod decoder;
pub mod encoder;
pub mod nv12_fd;
pub mod protocol;
pub mod quota;
pub mod server;
#[cfg(target_os = "android")]
mod session;
pub mod store;
pub(crate) mod util;

#[cfg(target_os = "android")]
pub use decoder::bridge::NativeVideoCommand;
#[cfg(target_os = "android")]
pub use protocol::{
    NativeCodecEvent, NativeVideoCodec, NativeVideoCodecCap, NativeVideoEncoderCap,
    NativeVideoInputMeta,
};
#[cfg(target_os = "android")]
pub use session::{CodecError, NativeCodecSession};

#[cfg(target_os = "android")]
uniffi::setup_scaffolding!();

#[cfg(target_os = "android")]
pub(crate) fn init_android_logger() {
    use std::sync::Once;
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("AslCodec"),
        );
    });
}
