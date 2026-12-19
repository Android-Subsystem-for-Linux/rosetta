//! Wire command handlers for `/dev/video33` hardware video encoder operations.

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use zerocopy::FromBytes;

use crate::encoder::instance::{EncoderInstance, EncoderRuntimeDeps};
use crate::protocol::{
    NativeVideoCodec, VIDEO_ENC_CMD_CREATE, VIDEO_ENC_CMD_DESTROY, VIDEO_ENC_CMD_DRAIN,
    VIDEO_ENC_CMD_FLUSH, VIDEO_ENC_CMD_QUERY_CAPS, VIDEO_ENC_CMD_QUEUE_CAPTURE,
    VIDEO_ENC_CMD_QUEUE_INPUT, VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT,
    VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT, VIDEO_ENC_CMD_SET_PARAMS, VideoEncCreateReq,
    VideoEncQueueInputReq, VideoEncRegisterSlotReq, VideoEncSetParamsReq, VideoSlotReq,
    encode_enc_evt_input_done, encode_resp_enc_caps, encode_resp_ok,
};
use crate::util::MutexUnpoisonExt;

use super::conn::{ClientState, ServerShared, send_reply};

pub(super) async fn dispatch_encoder_cmd(
    opcode: u32,
    seq: u32,
    data: &[u8],
    fds: Vec<OwnedFd>,
    shared: &Arc<ServerShared>,
    client: &mut ClientState,
) {
    match opcode {
        VIDEO_ENC_CMD_QUERY_CAPS => {
            send_reply(
                &client.out_tx,
                &encode_resp_enc_caps(seq, &shared.encoder_caps),
            );
        }
        VIDEO_ENC_CMD_CREATE => {
            if let Some(old) = client.active_encoder.take() {
                destroy_encoder(&old, shared).await;
            }
            let status = handle_encoder_create(data, shared, client);
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT | VIDEO_ENC_CMD_REGISTER_CAPTURE_SLOT => {
            let status = handle_enc_register_slot(
                opcode == VIDEO_ENC_CMD_REGISTER_OUTPUT_SLOT,
                client.active_encoder.as_deref(),
                data,
                fds,
            );
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_ENC_CMD_QUEUE_INPUT => handle_enc_queue_input(client, data, fds),
        VIDEO_ENC_CMD_QUEUE_CAPTURE => {
            if let (Some(enc), Ok((req, _))) = (
                client.active_encoder.as_deref(),
                VideoSlotReq::read_from_prefix(data),
            ) {
                let _ = enc.queue_capture(req.index_or_handle);
            }
        }
        VIDEO_ENC_CMD_SET_PARAMS => {
            let status = handle_enc_set_params(client.active_encoder.as_deref(), data);
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_ENC_CMD_DRAIN => {
            let status = match client.active_encoder.as_ref() {
                Some(enc) => enc.drain().await,
                None => -libc::EINVAL,
            };
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_ENC_CMD_FLUSH => {
            let status = match client.active_encoder.as_ref() {
                Some(enc) => enc.flush().await,
                None => -libc::EINVAL,
            };
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_ENC_CMD_DESTROY => {
            if let Some(old) = client.active_encoder.take() {
                destroy_encoder(&old, shared).await;
            }
            send_reply(&client.out_tx, &encode_resp_ok(seq, 0));
        }
        _ => send_reply(&client.out_tx, &encode_resp_ok(seq, -libc::EINVAL)),
    }
}

pub(super) async fn destroy_encoder(enc: &EncoderInstance, shared: &ServerShared) {
    shared.encoders.lock_unpoison().remove(&enc.id);
    enc.destroy().await;
}

fn handle_enc_register_slot(
    is_output: bool,
    encoder: Option<&EncoderInstance>,
    data: &[u8],
    fds: Vec<OwnedFd>,
) -> i32 {
    let (Some(enc), Ok((req, _))) = (encoder, VideoEncRegisterSlotReq::read_from_prefix(data))
    else {
        return -libc::EINVAL;
    };
    if fds.len() != 1 {
        return -libc::EINVAL;
    }
    let fd = fds.into_iter().next().expect("checked len == 1");
    if is_output {
        enc.register_output_slot(req.slot_index, req.size, &fd)
    } else {
        enc.register_capture_slot(req.slot_index, req.size, &fd)
    }
}

fn handle_enc_queue_input(client: &ClientState, data: &[u8], fds: Vec<OwnedFd>) {
    let Ok((req, _)) = VideoEncQueueInputReq::read_from_prefix(data) else {
        return;
    };
    let status = match client.active_encoder.as_ref() {
        Some(enc) => enc.queue_input(&req, fds),
        None => -libc::EINVAL,
    };
    if status != 0 {
        send_reply(
            &client.out_tx,
            &encode_enc_evt_input_done(req.buf_index, status, false),
        );
    }
}

fn handle_enc_set_params(encoder: Option<&EncoderInstance>, data: &[u8]) -> i32 {
    match (encoder, VideoEncSetParamsReq::read_from_prefix(data)) {
        (Some(enc), Ok((req, _))) => enc.set_params(&req),
        _ => -libc::EINVAL,
    }
}

fn handle_encoder_create(data: &[u8], shared: &Arc<ServerShared>, client: &mut ClientState) -> i32 {
    let Ok((req, _)) = VideoEncCreateReq::read_from_prefix(data) else {
        return -libc::EINVAL;
    };
    let Some(codec) = NativeVideoCodec::from_wire_id(req.codec_id) else {
        return -libc::ENOTSUP;
    };
    let Some(cap) = shared
        .encoder_caps
        .iter()
        .find(|c| c.codec == codec)
        .cloned()
    else {
        return -libc::ENOTSUP;
    };
    let permit = match shared.quota.try_acquire_instance(client.owner_id) {
        Ok(p) => p,
        Err(errno) => return errno,
    };
    let enc_id = shared.next_id.fetch_add(1, Ordering::Relaxed);
    let deps = EncoderRuntimeDeps {
        frame_store: Arc::clone(&shared.frame_store),
        ahb_receiver: Arc::clone(&shared.ahb_receiver),
        ahb_inbox: Arc::clone(&shared.ahb_inbox),
        out_tx: client.out_tx.clone(),
    };
    match EncoderInstance::create(enc_id, &req, cap, deps, permit) {
        Ok(enc) => {
            shared
                .encoders
                .lock_unpoison()
                .insert(enc_id, Arc::clone(&enc));
            client.active_encoder = Some(enc);
            0
        }
        Err(errno) => errno,
    }
}
