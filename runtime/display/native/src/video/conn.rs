//! Per-client `<socketDir>/video` `SOCK_SEQPACKET` connection loop and command handlers.

use std::collections::{HashMap, VecDeque};
use std::io::IoSlice;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use log::warn;
use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
use rustix::io::dup;
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketFlags, accept_with, recvmsg, sendmsg,
};

use crate::pixel::{DRM_FORMAT_NV12, DRM_FORMAT_P010};

use super::image_reader::VideoImageReader;
use super::instance::{DecoderInstance, DecoderState, PendingInput, QueuedCapture};
use super::protocol::*;
use super::server::VideoCallbacks;
use super::store::VideoFrameStore;

#[allow(clippy::too_many_arguments)]
pub(super) fn accept_loop(
    listener: OwnedFd,
    stop: Arc<AtomicBool>,
    caps: Arc<Vec<CodecCap>>,
    next_id: Arc<AtomicU64>,
    decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>>,
    frame_store: Arc<VideoFrameStore>,
    callbacks: Arc<dyn VideoCallbacks>,
) {
    while !stop.load(Ordering::Acquire) {
        match accept_with(&listener, SocketFlags::CLOEXEC) {
            Ok(client_fd) => {
                let caps_c = Arc::clone(&caps);
                let next_c = Arc::clone(&next_id);
                let decoders_c = Arc::clone(&decoders);
                let store_c = Arc::clone(&frame_store);
                let cb_c = Arc::clone(&callbacks);
                let _ = thread::Builder::new()
                    .name("rosetta-video-client".into())
                    .spawn(move || {
                        serve_client(client_fd, caps_c, next_c, decoders_c, store_c, cb_c);
                    });
            }
            Err(_) if stop.load(Ordering::Acquire) => break,
            Err(err) => {
                warn!("video accept failed: {err}");
                break;
            }
        }
    }
}

fn serve_client(
    conn: OwnedFd,
    caps: Arc<Vec<CodecCap>>,
    next_id: Arc<AtomicU64>,
    decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>>,
    frame_store: Arc<VideoFrameStore>,
    callbacks: Arc<dyn VideoCallbacks>,
) {
    let mut active_decoder: Option<Arc<DecoderInstance>> = None;
    let mut buf = [0u8; 4096];
    let mut cmsg_space = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];

    loop {
        let mut iov = [std::io::IoSliceMut::new(&mut buf)];
        let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
        let res = recvmsg(&conn, &mut iov, &mut anc, RecvFlags::CMSG_CLOEXEC);
        let Ok(msg) = res else { break };
        if msg.bytes == 0 {
            break;
        }
        let mut fds: Vec<OwnedFd> = Vec::new();
        for cmsg in anc.drain() {
            if let RecvAncillaryMessage::ScmRights(iter) = cmsg {
                fds.extend(iter);
            }
        }
        let data = &buf[..msg.bytes];
        let (Some(opcode), Some(seq)) = (read_u32(data, 0), read_u32(data, 4)) else {
            break;
        };

        match opcode {
            VIDEO_CMD_QUERY_CAPS => {
                let resp = encode_resp_caps(seq, &caps);
                let _ = send_seqpacket(conn.as_fd(), &resp, &[]);
            }
            VIDEO_CMD_CREATE => {
                if let Some(old) = active_decoder.take() {
                    destroy_instance(&old, &decoders, &callbacks);
                }
                let status = handle_create_cmd(
                    data,
                    &conn,
                    &caps,
                    &next_id,
                    &decoders,
                    &frame_store,
                    &callbacks,
                    &mut active_decoder,
                );
                let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, status), &[]);
            }
            VIDEO_CMD_QUEUE_INPUT => {
                let status = match active_decoder.as_ref() {
                    Some(inst) => handle_queue_input(inst, data, fds),
                    None => -libc::EINVAL,
                };
                if status != 0 {
                    let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, status), &[]);
                }
            }
            VIDEO_CMD_QUEUE_CAPTURE => {
                let status = match active_decoder.as_ref() {
                    Some(inst) => handle_queue_capture(inst, data, fds),
                    None => -libc::EINVAL,
                };
                if status != 0 {
                    let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, status), &[]);
                }
            }
            VIDEO_CMD_RELEASE_CAPTURE => {
                if let (Some(inst), Some(cap_index)) = (active_decoder.as_ref(), read_u32(data, 8))
                {
                    if cap_index == u32::MAX {
                        let handles: Vec<u32> = {
                            let mut st = inst.state.lock().unwrap_or_else(|e| e.into_inner());
                            st.queued_captures.clear();
                            st.active_handles.drain().map(|(_, h)| h).collect()
                        };
                        for h in handles {
                            frame_store.release(h, None);
                        }
                    } else {
                        let handle = inst
                            .state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .active_handles
                            .remove(&cap_index);
                        if let Some(h) = handle {
                            frame_store.release(h, None);
                        }
                    }
                }
            }
            VIDEO_CMD_FLUSH => {
                let status = if let Some(inst) = active_decoder.as_ref() {
                    inst.flush();
                    0
                } else {
                    -libc::EINVAL
                };
                let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, status), &[]);
            }
            VIDEO_CMD_DRAIN => {
                let status = if let Some(inst) = active_decoder.as_ref() {
                    {
                        let mut st = inst.state.lock().unwrap_or_else(|e| e.into_inner());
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
                } else {
                    -libc::EINVAL
                };
                let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, status), &[]);
            }
            VIDEO_CMD_READ_FRAME => {
                let status = handle_read_frame(&frame_store, data, fds);
                let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, status), &[]);
            }
            VIDEO_CMD_DESTROY => {
                if let Some(old) = active_decoder.take() {
                    destroy_instance(&old, &decoders, &callbacks);
                }
                let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, 0), &[]);
            }
            _ => {
                let _ = send_seqpacket(conn.as_fd(), &encode_resp_ok(seq, -libc::EINVAL), &[]);
            }
        }
    }

    if let Some(inst) = active_decoder.take() {
        destroy_instance(&inst, &decoders, &callbacks);
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_create_cmd(
    data: &[u8],
    conn: &OwnedFd,
    caps: &[CodecCap],
    next_id: &AtomicU64,
    decoders: &Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>>,
    frame_store: &Arc<VideoFrameStore>,
    callbacks: &Arc<dyn VideoCallbacks>,
    slot: &mut Option<Arc<DecoderInstance>>,
) -> i32 {
    let (Some(codec_id), Some(width), Some(height), Some(pool_size), Some(flags)) = (
        read_u32(data, 8),
        read_u32(data, 12),
        read_u32(data, 16),
        read_u32(data, 20),
        read_u32(data, 24),
    ) else {
        return -libc::EINVAL;
    };
    let Some(cap) = caps.iter().find(|c| c.codec_id == codec_id) else {
        return -libc::ENOTSUP;
    };
    let w = (width as i32).clamp(16, cap.max_width.max(16) as i32);
    let h = (height as i32).clamp(16, cap.max_height.max(16) as i32);
    let cpu_readable = (flags & VIDEO_CREATE_FLAG_CPU_READABLE) != 0;
    let ten_bit = (cap.flags & CODEC_FLAG_10BIT_P010) != 0 && (flags & (1 << 1)) != 0;
    let decoder_id = next_id.fetch_add(1, Ordering::Relaxed);

    let decoders_cb = Arc::clone(decoders);
    let reader =
        match VideoImageReader::new(w, h, pool_size as usize, cpu_readable, ten_bit, move || {
            let inst = decoders_cb
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&decoder_id)
                .cloned();
            if let Some(inst) = inst {
                inst.handle_image_available();
            }
        }) {
            Ok(r) => r,
            Err(err) => {
                warn!("video create reader failed: {err}");
                return -libc::ENOMEM;
            }
        };

    let surface_window = match reader.native_window_handle() {
        Ok(win) => win,
        Err(err) => {
            warn!("video getWindow failed: {err}");
            return -libc::EIO;
        }
    };
    let conn_dup = match dup(conn) {
        Ok(fd) => fd,
        Err(_) => return -libc::EMFILE,
    };

    let fourcc = if ten_bit {
        DRM_FORMAT_P010
    } else {
        DRM_FORMAT_NV12
    };
    let inst = Arc::new(DecoderInstance {
        id: decoder_id,
        reader,
        in_flight_images: Arc::new(AtomicUsize::new(0)),
        conn_fd: conn_dup,
        send_lock: Mutex::new(()),
        release_lock: Mutex::new(()),
        state: Mutex::new(DecoderState {
            generation: 1,
            width: w,
            height: h,
            crop_left: 0,
            crop_top: 0,
            crop_width: w,
            crop_height: h,
            fourcc,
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
        callbacks: Arc::clone(callbacks),
        frame_store: Arc::clone(frame_store),
    });

    decoders
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(decoder_id, Arc::clone(&inst));

    if let Err(err) = callbacks.on_create_decoder(decoder_id, codec_id, w, h, surface_window) {
        warn!("MediaCodec create failed for codec={codec_id} {w}x{h}: {err}");
        decoders
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&decoder_id);
        return -libc::EIO;
    }

    *slot = Some(inst);
    0
}

fn handle_queue_input(inst: &DecoderInstance, data: &[u8], mut fds: Vec<OwnedFd>) -> i32 {
    let (Some(buf_index), Some(offset), Some(len), Some(flags), Some(pts_us)) = (
        read_u32(data, 8),
        read_u32(data, 12),
        read_u32(data, 16),
        read_u32(data, 20),
        read_i64(data, 24),
    ) else {
        return -libc::EINVAL;
    };
    let fd = if fds.is_empty() {
        None
    } else {
        Some(fds.remove(0))
    };
    {
        let mut st = inst.state.lock().unwrap_or_else(|e| e.into_inner());
        st.pending_v4l2_inputs.push_back(PendingInput {
            buf_index: Some(buf_index),
            fd,
            offset,
            len,
            pts_us,
            flags,
        });
    }
    inst.dispatch_ready_inputs();
    0
}

fn handle_queue_capture(inst: &DecoderInstance, data: &[u8], mut fds: Vec<OwnedFd>) -> i32 {
    let Some(cap_index) = read_u32(data, 8) else {
        return -libc::EINVAL;
    };
    let cpu_memfd = if fds.is_empty() {
        None
    } else {
        Some(fds.remove(0))
    };
    let old_handle = {
        let mut st = inst.state.lock().unwrap_or_else(|e| e.into_inner());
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

fn handle_read_frame(frame_store: &VideoFrameStore, data: &[u8], mut fds: Vec<OwnedFd>) -> i32 {
    let Some(frame_handle) = read_u32(data, 8) else {
        return -libc::EINVAL;
    };
    if fds.is_empty() {
        return -libc::EINVAL;
    }
    let dst_fd = fds.remove(0);
    let Some(img) = frame_store.get_image(frame_handle) else {
        return -libc::ENOENT;
    };
    match img.copy_nv12_to_fd(dst_fd.as_fd()) {
        Ok(_) => 0,
        Err(err) => {
            warn!("video read_frame({frame_handle:#x}) failed: {err}");
            -libc::EIO
        }
    }
}

fn destroy_instance(
    inst: &Arc<DecoderInstance>,
    decoders: &Mutex<HashMap<u64, Arc<DecoderInstance>>>,
    callbacks: &Arc<dyn VideoCallbacks>,
) {
    {
        let st = inst.state.lock().unwrap_or_else(|e| e.into_inner());
        if !st.awaiting_images.is_empty()
            || !st.ready_mc_outputs.is_empty()
            || (st.eos_pending && !st.eos_sent)
        {
            warn!(
                "video decoder {} destroy with pending state: awaiting={} ready_out={} queued_cap={} in_flight={} eos_pending={} eos_sent={}",
                inst.id,
                st.awaiting_images.len(),
                st.ready_mc_outputs.len(),
                st.queued_captures.len(),
                inst.in_flight_images.load(Ordering::Acquire),
                st.eos_pending,
                st.eos_sent,
            );
        }
    }
    decoders
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&inst.id);
    // Destroy Kotlin MediaCodec + Surface BEFORE releasing frames / dropping AImageReader.
    callbacks.on_destroy_decoder(inst.id);
    inst.release_all_captures();
}

pub(super) fn create_video_token_memfd() -> Result<OwnedFd, String> {
    let fd = memfd_create(
        "asl-video-dmabuf",
        MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
    )
    .map_err(|e| format!("memfd_create(asl-video-dmabuf): {e}"))?;
    ftruncate(&fd, 4096).map_err(|e| format!("ftruncate video token: {e}"))?;
    let _ = fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL);
    Ok(fd)
}

pub(super) fn send_seqpacket(
    sock: BorrowedFd<'_>,
    payload: &[u8],
    fds: &[BorrowedFd<'_>],
) -> Result<(), String> {
    let iov = [IoSlice::new(payload)];
    let mut cmsg_buf = [std::mem::MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut anc = SendAncillaryBuffer::new(&mut cmsg_buf);
    if !fds.is_empty() {
        anc.push(SendAncillaryMessage::ScmRights(fds));
    }
    sendmsg(sock, &iov, &mut anc, SendFlags::NOSIGNAL)
        .map(|_| ())
        .map_err(|e| format!("video sendmsg: {e}"))
}
