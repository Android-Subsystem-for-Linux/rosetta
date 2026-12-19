//! Wire command handlers for `/dev/video32` hardware video decoder operations.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use log::warn;
use tokio::sync::mpsc;
use zerocopy::FromBytes;

use crate::decoder::bridge::NativeVideoCommand;
use crate::decoder::instance::{DecoderInstance, DecoderState, PendingInput, QueuedCapture};
use crate::decoder::reader::DecoderImageReader;
use crate::protocol::{
    ColorMeta, FOURCC_NV12, FOURCC_P010, NativeVideoCodec, VIDEO_CMD_CREATE, VIDEO_CMD_DESTROY,
    VIDEO_CMD_DRAIN, VIDEO_CMD_FLUSH, VIDEO_CMD_QUERY_CAPS, VIDEO_CMD_QUEUE_CAPTURE,
    VIDEO_CMD_QUEUE_INPUT, VIDEO_CMD_READ_FRAME, VIDEO_CMD_RELEASE_CAPTURE,
    VIDEO_CREATE_FLAG_10BIT, VIDEO_CREATE_FLAG_CPU_READABLE, VIDEO_INPUT_FLAG_EOS, VideoCreateReq,
    VideoQueueInputReq, VideoSlotReq, encode_resp_caps, encode_resp_ok,
};
use crate::quota::InstancePermit;
use crate::server::OutboundPacket;
use crate::store::LocalFrameStore;
use crate::util::MutexUnpoisonExt;

use super::conn::{ClientState, ServerShared, send_reply};

pub(super) async fn dispatch_decoder_cmd(
    opcode: u32,
    seq: u32,
    data: &[u8],
    fds: Vec<OwnedFd>,
    shared: &Arc<ServerShared>,
    client: &mut ClientState,
) {
    match opcode {
        VIDEO_CMD_QUERY_CAPS => {
            send_reply(&client.out_tx, &encode_resp_caps(seq, &shared.decoder_caps));
        }
        VIDEO_CMD_CREATE => {
            if let Some(old) = client.active_decoder.take() {
                destroy_decoder(&old, shared).await;
            }
            let status = handle_decoder_create(data, shared, client).await;
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_CMD_QUEUE_INPUT => {
            let status = client
                .active_decoder
                .as_ref()
                .map_or(-libc::EINVAL, |inst| {
                    handle_dec_queue_input(inst, data, fds)
                });
            if status != 0 {
                send_reply(&client.out_tx, &encode_resp_ok(seq, status));
            }
        }
        VIDEO_CMD_QUEUE_CAPTURE => {
            let status = client
                .active_decoder
                .as_ref()
                .map_or(-libc::EINVAL, |inst| {
                    handle_dec_queue_capture(inst, data, fds)
                });
            if status != 0 {
                send_reply(&client.out_tx, &encode_resp_ok(seq, status));
            }
        }
        VIDEO_CMD_RELEASE_CAPTURE => {
            if let (Some(inst), Ok((req, _))) = (
                client.active_decoder.as_ref(),
                VideoSlotReq::read_from_prefix(data),
            ) {
                release_capture_slot(inst, &shared.frame_store, req.index_or_handle);
            }
        }
        VIDEO_CMD_FLUSH => {
            let status = if let Some(inst) = client.active_decoder.as_ref() {
                inst.flush().await;
                0
            } else {
                -libc::EINVAL
            };
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_CMD_DRAIN => {
            let status = client
                .active_decoder
                .as_deref()
                .map_or(-libc::EINVAL, handle_dec_drain);
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_CMD_READ_FRAME => {
            let status = handle_read_frame(&shared.frame_store, data, fds).await;
            send_reply(&client.out_tx, &encode_resp_ok(seq, status));
        }
        VIDEO_CMD_DESTROY => {
            if let Some(old) = client.active_decoder.take() {
                destroy_decoder(&old, shared).await;
            }
            send_reply(&client.out_tx, &encode_resp_ok(seq, 0));
        }
        _ => send_reply(&client.out_tx, &encode_resp_ok(seq, -libc::EINVAL)),
    }
}

pub(super) async fn destroy_decoder(inst: &DecoderInstance, shared: &ServerShared) {
    shared.decoders.lock_unpoison().remove(&inst.id);
    // Destroy Kotlin MediaCodec + Surface BEFORE releasing frames / dropping AImageReader.
    let _ = shared
        .bridge
        .request(|request_id| NativeVideoCommand::Destroy {
            request_id,
            decoder_id: inst.id,
        })
        .await;
    inst.release_all_captures();
    inst.unregister_pool_buffers(&shared.ahb_broker);
}

fn handle_dec_drain(inst: &DecoderInstance) -> i32 {
    {
        let mut st = inst.state.lock_unpoison();
        st.pending_v4l2_inputs.push_back(PendingInput {
            buf_index: None,
            fd: None,
            offset: 0,
            len: 0,
            pts_us: 0,
            flags: VIDEO_INPUT_FLAG_EOS,
        });
    }
    inst.dispatch_ready_inputs();
    0
}

async fn handle_decoder_create(
    data: &[u8],
    shared: &Arc<ServerShared>,
    client: &mut ClientState,
) -> i32 {
    let Ok((req, _)) = VideoCreateReq::read_from_prefix(data) else {
        return -libc::EINVAL;
    };
    let Some(codec) = NativeVideoCodec::from_wire_id(req.codec_id) else {
        return -libc::ENOTSUP;
    };
    let Some(cap) = shared.decoder_caps.iter().find(|c| c.codec == codec) else {
        return -libc::ENOTSUP;
    };
    let permit = match shared.quota.try_acquire_instance(client.owner_id) {
        Ok(p) => p,
        Err(errno) => return errno,
    };

    let w = (req.width as i32).clamp(16, cap.max_width.max(16) as i32);
    let h = (req.height as i32).clamp(16, cap.max_height.max(16) as i32);
    let cpu_readable = (req.flags & VIDEO_CREATE_FLAG_CPU_READABLE) != 0;
    let ten_bit = cap.ten_bit_p010 && (req.flags & VIDEO_CREATE_FLAG_10BIT) != 0;
    let decoder_id = shared.next_id.fetch_add(1, Ordering::Relaxed);

    let (inst, surface_window) = match build_decoder_instance(
        decoder_id,
        w,
        h,
        req.pool_size as usize,
        cpu_readable,
        ten_bit,
        shared,
        client.out_tx.clone(),
        permit,
    ) {
        Ok(pair) => pair,
        Err(errno) => return errno,
    };

    shared
        .decoders
        .lock_unpoison()
        .insert(decoder_id, Arc::clone(&inst));

    if let Err(err) = shared
        .bridge
        .request(|request_id| NativeVideoCommand::Create {
            request_id,
            decoder_id,
            codec,
            width: w,
            height: h,
            surface_window,
        })
        .await
    {
        warn!("MediaCodec decode create failed for codec={codec:?} {w}x{h}: {err}");
        shared.decoders.lock_unpoison().remove(&decoder_id);
        return -libc::EIO;
    }

    client.active_decoder = Some(inst);
    0
}

#[allow(
    clippy::too_many_arguments,
    reason = "builder assembling decoder reader, state, and quota permit"
)]
fn build_decoder_instance(
    decoder_id: u64,
    width: i32,
    height: i32,
    pool_size: usize,
    cpu_readable: bool,
    ten_bit: bool,
    shared: &Arc<ServerShared>,
    out_tx: mpsc::UnboundedSender<OutboundPacket>,
    permit: InstancePermit,
) -> Result<(Arc<DecoderInstance>, u64), i32> {
    let decoders_cb = Arc::clone(&shared.decoders);
    let reader =
        DecoderImageReader::new(width, height, pool_size, cpu_readable, ten_bit, move || {
            let inst = decoders_cb.lock_unpoison().get(&decoder_id).cloned();
            if let Some(inst) = inst {
                inst.handle_image_available();
            }
        })
        .map_err(|err| {
            warn!("codec create reader failed: {err}");
            -libc::ENOMEM
        })?;

    let surface_window = reader.native_window_handle().map_err(|err| {
        warn!("codec reader getWindow failed: {err}");
        -libc::EIO
    })?;

    let inst = Arc::new(DecoderInstance {
        id: decoder_id,
        reader,
        in_flight_images: Arc::new(AtomicUsize::new(0)),
        out_tx,
        state: Mutex::new(DecoderState {
            generation: 1,
            width,
            height,
            crop_left: 0,
            crop_top: 0,
            crop_width: width,
            crop_height: height,
            fourcc: if ten_bit { FOURCC_P010 } else { FOURCC_NV12 },
            color: ColorMeta::default(),
            idle_mc_inputs: VecDeque::new(),
            pending_v4l2_inputs: VecDeque::new(),
            in_flight_fills: HashMap::new(),
            ready_mc_outputs: VecDeque::new(),
            queued_captures: VecDeque::new(),
            awaiting_images: VecDeque::new(),
            sending_outputs: 0,
            active_handles: HashMap::new(),
            eos_pending: false,
            eos_sent: false,
        }),
        bridge: Arc::clone(&shared.bridge),
        frame_store: Arc::clone(&shared.frame_store),
        _permit: permit,
    });
    Ok((inst, surface_window))
}

fn handle_dec_queue_input(inst: &DecoderInstance, data: &[u8], fds: Vec<OwnedFd>) -> i32 {
    let Ok((req, _)) = VideoQueueInputReq::read_from_prefix(data) else {
        return -libc::EINVAL;
    };
    let fd = fds.into_iter().next();
    {
        let mut st = inst.state.lock_unpoison();
        st.pending_v4l2_inputs.push_back(PendingInput {
            buf_index: Some(req.buf_index),
            fd,
            offset: req.offset,
            len: req.length,
            pts_us: req.pts_us,
            flags: req.flags,
        });
    }
    inst.dispatch_ready_inputs();
    0
}

fn handle_dec_queue_capture(inst: &DecoderInstance, data: &[u8], fds: Vec<OwnedFd>) -> i32 {
    let Ok((req, _)) = VideoSlotReq::read_from_prefix(data) else {
        return -libc::EINVAL;
    };
    let cap_index = req.index_or_handle;
    let cpu_memfd = fds.into_iter().next();
    let old_handle = {
        let mut st = inst.state.lock_unpoison();
        let old = st.active_handles.remove(&cap_index);
        st.queued_captures.push_back(QueuedCapture {
            cap_index,
            cpu_memfd,
        });
        old
    };
    if let Some(h) = old_handle {
        inst.frame_store.release(h, None);
    }
    inst.dispatch_ready_outputs();
    0
}

fn release_capture_slot(inst: &DecoderInstance, frame_store: &LocalFrameStore, cap_index: u32) {
    if cap_index == u32::MAX {
        let handles: Vec<u32> = {
            let mut st = inst.state.lock_unpoison();
            st.queued_captures.clear();
            st.active_handles.drain().map(|(_, h)| h).collect()
        };
        for h in handles {
            frame_store.release(h, None);
        }
    } else {
        let handle = inst.state.lock_unpoison().active_handles.remove(&cap_index);
        if let Some(h) = handle {
            frame_store.release(h, None);
        }
    }
}

async fn handle_read_frame(frame_store: &LocalFrameStore, data: &[u8], fds: Vec<OwnedFd>) -> i32 {
    let Ok((req, _)) = VideoSlotReq::read_from_prefix(data) else {
        return -libc::EINVAL;
    };
    let Some(dst_fd) = fds.into_iter().next() else {
        return -libc::EINVAL;
    };
    let Some(frame) = frame_store.get(req.index_or_handle) else {
        return -libc::ENOENT;
    };
    match tokio::task::spawn_blocking(move || frame.copy_nv12_to_fd(dst_fd.as_fd())).await {
        Ok(Ok(_)) => 0,
        Ok(Err(err)) => {
            warn!("codec read_frame({:#x}) failed: {err}", req.index_or_handle);
            -libc::EIO
        }
        Err(err) => {
            warn!(
                "codec read_frame({:#x}) task failed: {err}",
                req.index_or_handle
            );
            -libc::EIO
        }
    }
}
