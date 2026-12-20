//! D-Bus operation handlers for `/dev/video33` hardware video encoder operations.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use asl_dbus::{Errno, ErrnoError, errno_to_dbus};
use asl_foundation::sync::MutexUnpoisonExt;
use tokio::sync::mpsc;

use crate::encoder::instance::{EncoderInstance, EncoderRuntimeDeps};
use crate::protocol::{EncCreateParams, EncQueueInputParams, NativeVideoCodec};
use crate::server::CodecSignal;

use super::conn::ServerShared;

pub(super) async fn destroy_encoder(enc: &EncoderInstance, shared: &ServerShared) {
    shared.encoders.lock_unpoison().remove(&enc.id);
    enc.destroy().await;
}

pub(super) fn create_encoder(
    req: &EncCreateParams,
    owner_id: u64,
    shared: &Arc<ServerShared>,
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
) -> asl_dbus::Result<Arc<EncoderInstance>> {
    let Some(codec) = NativeVideoCodec::from_wire_id(req.codec_id) else {
        return Err(errno_to_dbus(Errno::EOPNOTSUPP));
    };
    let Some(cap) = shared
        .encoder_caps
        .iter()
        .find(|c| c.codec == codec)
        .cloned()
    else {
        return Err(errno_to_dbus(Errno::EOPNOTSUPP));
    };
    let permit = shared
        .quota
        .try_acquire_instance(owner_id)
        .map_err(|errno| ErrnoError::from_raw(errno, "encoder quota exceeded"))?;
    let enc_id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    let deps = EncoderRuntimeDeps {
        frame_store: Arc::clone(&shared.frame_store),
        ahb_receiver: Arc::clone(&shared.ahb_receiver),
        ahb_inbox: Arc::clone(&shared.ahb_inbox),
        signal_tx,
    };
    let enc = EncoderInstance::create(enc_id, req, cap, deps, permit)
        .map_err(|errno| ErrnoError::from_raw(errno, "encoder create failed"))?;
    shared
        .encoders
        .lock_unpoison()
        .insert(enc_id, Arc::clone(&enc));
    Ok(enc)
}

pub(super) fn queue_encoder_input(
    encoder: Option<&EncoderInstance>,
    req: &EncQueueInputParams,
    fds: Vec<OwnedFd>,
    signal_tx: &mpsc::UnboundedSender<CodecSignal>,
) {
    let status = match encoder {
        Some(enc) => enc.queue_input(req, fds),
        None => -libc::EINVAL,
    };
    if status != 0 {
        let _ = signal_tx.send(CodecSignal::EncInputDone {
            buf_index: req.buf_index,
            status,
            release_fence: None,
        });
    }
}
