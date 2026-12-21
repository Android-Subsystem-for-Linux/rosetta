//! D-Bus operation handlers for `/dev/video32` hardware video decoder operations.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use asl_dbus::{Errno, ErrnoError, errno_to_dbus, errno_with_msg};
use asl_foundation::sync::MutexUnpoisonExt;
use log::warn;
use tokio::sync::mpsc;

use crate::decoder::bridge::NativeVideoCommand;
use crate::decoder::instance::{DecoderInstance, DecoderState, PendingInput, QueuedCapture};
use crate::decoder::reader::DecoderImageReader;
use crate::nv12_fd::CaptureMmapCache;
use crate::protocol::{
    ColorMeta, FOURCC_NV12, FOURCC_P010, NativeVideoCodec, VIDEO_CREATE_FLAG_10BIT,
    VIDEO_CREATE_FLAG_CPU_READABLE, VIDEO_INPUT_FLAG_EOS,
};
use crate::quota::InstancePermit;
use crate::server::CodecSignal;
use crate::store::LocalFrameStore;

use super::conn::ServerShared;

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

pub(super) fn drain_decoder(inst: &DecoderInstance) {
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
}

#[expect(
    clippy::too_many_arguments,
    reason = "create_decoder maps directly from dev.asl.Codec1.Create wire parameters"
)]
pub(super) async fn create_decoder(
    codec_id: u32,
    width: u32,
    height: u32,
    pool_size: u32,
    flags: u32,
    owner_id: u64,
    shared: &Arc<ServerShared>,
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
) -> asl_dbus::Result<Arc<DecoderInstance>> {
    let Some(codec) = NativeVideoCodec::from_wire_id(codec_id) else {
        return Err(errno_to_dbus(Errno::EOPNOTSUPP));
    };
    let Some(cap) = shared.decoder_caps.iter().find(|c| c.codec == codec) else {
        return Err(errno_to_dbus(Errno::EOPNOTSUPP));
    };
    let permit = shared
        .quota
        .try_acquire_instance(owner_id)
        .map_err(|errno| ErrnoError::from_raw(errno, "decoder quota exceeded"))?;

    let w = (width as i32).clamp(16, cap.max_width.max(16) as i32);
    let h = (height as i32).clamp(16, cap.max_height.max(16) as i32);
    let cpu_readable = (flags & VIDEO_CREATE_FLAG_CPU_READABLE) != 0;
    let ten_bit = cap.ten_bit_p010 && (flags & VIDEO_CREATE_FLAG_10BIT) != 0;
    let decoder_id = shared.next_id.fetch_add(1, Ordering::Relaxed);

    let (inst, surface_window) = build_decoder_instance(
        decoder_id,
        w,
        h,
        pool_size as usize,
        cpu_readable,
        ten_bit,
        shared,
        signal_tx,
        permit,
    )?;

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
        .unwrap_or_else(|| Err("video host closed before completing command".to_owned()))
    {
        warn!("MediaCodec decode create failed for codec={codec:?} {w}x{h}: {err}");
        shared.decoders.lock_unpoison().remove(&decoder_id);
        return Err(errno_with_msg(Errno::EIO, err));
    }

    Ok(inst)
}

#[expect(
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
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
    permit: InstancePermit,
) -> asl_dbus::Result<(Arc<DecoderInstance>, u64)> {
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
            errno_with_msg(Errno::ENOMEM, err)
        })?;

    let surface_window = reader.native_window_handle().map_err(|err| {
        warn!("codec reader getWindow failed: {err}");
        errno_with_msg(Errno::EIO, err)
    })?;

    let inst = Arc::new(DecoderInstance {
        id: decoder_id,
        reader,
        in_flight_images: Arc::new(AtomicUsize::new(0)),
        signal_tx,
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
        capture_mmaps: CaptureMmapCache::new(),
        bridge: Arc::clone(&shared.bridge),
        frame_store: Arc::clone(&shared.frame_store),
        _permit: permit,
    });
    Ok((inst, surface_window))
}

pub(super) fn queue_decoder_input(
    inst: &DecoderInstance,
    buf_index: u32,
    offset: u32,
    length: u32,
    flags: u32,
    pts_us: i64,
    fd: Option<OwnedFd>,
) {
    {
        let mut st = inst.state.lock_unpoison();
        st.pending_v4l2_inputs.push_back(PendingInput {
            buf_index: Some(buf_index),
            fd,
            offset,
            len: length,
            pts_us,
            flags,
        });
    }
    inst.dispatch_ready_inputs();
}

pub(super) fn queue_decoder_capture(
    inst: &DecoderInstance,
    cap_index: u32,
    cpu_memfd: Option<OwnedFd>,
) {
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
}

pub(super) fn release_capture_slot(
    inst: &DecoderInstance,
    frame_store: &LocalFrameStore,
    cap_index: u32,
) {
    if cap_index == u32::MAX {
        let handles: Vec<u32> = {
            let mut st = inst.state.lock_unpoison();
            st.queued_captures.clear();
            st.awaiting_images.clear();
            st.active_handles.drain().map(|(_, h)| h).collect()
        };
        for h in handles {
            frame_store.release(h, None);
        }
        inst.capture_mmaps.clear();
    } else {
        let handle = inst.state.lock_unpoison().active_handles.remove(&cap_index);
        if let Some(h) = handle {
            frame_store.release(h, None);
        }
        inst.capture_mmaps.remove(cap_index);
    }
}

pub(super) async fn read_stored_frame(
    frame_store: &LocalFrameStore,
    frame_handle: u32,
    dst_fd: OwnedFd,
) -> asl_dbus::Result<()> {
    let Some(frame) = frame_store.get(frame_handle) else {
        return Err(errno_to_dbus(Errno::ENOENT));
    };
    match tokio::task::spawn_blocking(move || frame.copy_nv12_to_fd(dst_fd.as_fd())).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(err)) => {
            warn!("codec read_frame({frame_handle:#x}) failed: {err}");
            Err(errno_with_msg(Errno::EIO, err))
        }
        Err(err) => {
            warn!("codec read_frame({frame_handle:#x}) task failed: {err}");
            Err(errno_with_msg(Errno::EIO, err.to_string()))
        }
    }
}
