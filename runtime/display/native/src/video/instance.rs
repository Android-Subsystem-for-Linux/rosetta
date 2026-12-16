//! Per-decoder state machine pairing V4L2 input/capture queues with async `MediaCodec` callbacks
//! and NDK `AImageReader` zero-copy frame acquisition.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use log::{debug, warn};
use tokio::sync::mpsc;

use super::bridge::{NativeVideoCommand, VideoCommandBridge};
use super::conn::{OutboundPacket, create_video_token_memfd};
use super::image_reader::VideoImageReader;
use super::protocol::*;
use super::store::VideoFrameStore;

pub(super) struct PendingInput {
    pub(super) buf_index: Option<u32>,
    pub(super) fd: Option<OwnedFd>,
    pub(super) offset: u32,
    pub(super) len: u32,
    pub(super) pts_us: i64,
    pub(super) flags: u32,
}

pub(super) struct ReadyOutput {
    pub(super) mc_index: i32,
    pub(super) pts_us: i64,
    pub(super) flags: u32,
}

pub(super) struct QueuedCapture {
    pub(super) cap_index: u32,
    pub(super) cpu_memfd: Option<OwnedFd>,
}

pub(super) struct AwaitingImage {
    pub(super) mc_index: i32,
    pub(super) cap_index: u32,
    pub(super) pts_us: i64,
    pub(super) flags: u32,
    pub(super) cpu_memfd: Option<OwnedFd>,
}

pub(super) struct DecoderState {
    pub(super) generation: u64,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) crop_left: i32,
    pub(super) crop_top: i32,
    pub(super) crop_width: i32,
    pub(super) crop_height: i32,
    pub(super) fourcc: u32,
    pub(super) color: ColorMeta,
    pub(super) idle_mc_inputs: VecDeque<i32>,
    pub(super) pending_v4l2_inputs: VecDeque<PendingInput>,
    pub(super) in_flight_fills: HashMap<i32, PendingInput>,
    pub(super) ready_mc_outputs: VecDeque<ReadyOutput>,
    pub(super) queued_captures: VecDeque<QueuedCapture>,
    pub(super) awaiting_images: VecDeque<AwaitingImage>,
    pub(super) sending_outputs: usize,
    pub(super) active_handles: HashMap<u32, u32>,
    pub(super) eos_pending: bool,
    pub(super) eos_sent: bool,
}

impl DecoderState {
    /// Marks EOS as sent and returns `true` once all queued and in-flight outputs have drained.
    pub(super) fn take_ready_eos(&mut self) -> bool {
        if self.eos_pending
            && self.awaiting_images.is_empty()
            && self.ready_mc_outputs.is_empty()
            && self.sending_outputs == 0
            && !self.eos_sent
        {
            self.eos_sent = true;
            true
        } else {
            false
        }
    }
}

pub(super) struct DecoderInstance {
    pub(super) id: u64,
    pub(super) reader: VideoImageReader,
    pub(super) in_flight_images: Arc<AtomicUsize>,
    pub(super) out_tx: mpsc::UnboundedSender<OutboundPacket>,
    pub(super) state: Mutex<DecoderState>,
    pub(super) bridge: Arc<VideoCommandBridge>,
    pub(super) frame_store: Arc<VideoFrameStore>,
}

impl DecoderInstance {
    pub(super) fn send_msg(&self, payload: &[u8], fds: Vec<OwnedFd>) {
        if self
            .out_tx
            .send(OutboundPacket {
                payload: payload.to_vec(),
                fds,
            })
            .is_err()
        {
            debug!("video decoder {}: client outbound channel closed", self.id);
        }
    }

    pub(super) fn dispatch_ready_inputs(&self) {
        let mut to_feed: Vec<(u64, i32)> = Vec::new();
        {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            while !st.idle_mc_inputs.is_empty() && !st.pending_v4l2_inputs.is_empty() {
                let mc_idx = st.idle_mc_inputs.pop_front().expect("checked non-empty");
                let input = st
                    .pending_v4l2_inputs
                    .pop_front()
                    .expect("checked non-empty");
                st.in_flight_fills.insert(mc_idx, input);
                to_feed.push((st.generation, mc_idx));
            }
        }
        for (generation, mc_idx) in to_feed {
            self.bridge.send(NativeVideoCommand::FeedInput {
                decoder_id: self.id,
                generation,
                mc_index: mc_idx,
            });
        }
    }

    pub(super) fn dispatch_ready_outputs(&self) {
        let to_release: Option<(u64, i32)> = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let max_imgs = self.reader.max_images;
            // Keep at most one unacquired frame in flight between MediaCodec.releaseOutputBuffer
            // and AImageReader_acquireNextImageAsync; Android's BufferQueue drops/replaces
            // unacquired frames when a second buffer is queued before the first is acquired.
            if !st.awaiting_images.is_empty()
                || st.ready_mc_outputs.is_empty()
                || st.queued_captures.is_empty()
                || self.in_flight_images.load(Ordering::Acquire) >= max_imgs
            {
                None
            } else {
                let out = st.ready_mc_outputs.pop_front().expect("checked non-empty");
                let cap = st.queued_captures.pop_front().expect("checked non-empty");
                st.awaiting_images.push_back(AwaitingImage {
                    mc_index: out.mc_index,
                    cap_index: cap.cap_index,
                    pts_us: out.pts_us,
                    flags: out.flags,
                    cpu_memfd: cap.cpu_memfd,
                });
                Some((st.generation, out.mc_index))
            }
        };
        if let Some((generation, mc_idx)) = to_release {
            self.bridge.send(NativeVideoCommand::ReleaseOutput {
                decoder_id: self.id,
                generation,
                mc_index: mc_idx,
                render: true,
            });
        }
    }

    pub(super) fn handle_image_available(self: &Arc<Self>) {
        loop {
            if self.in_flight_images.load(Ordering::Acquire) >= self.reader.max_images {
                break;
            }
            let dataspace = {
                let st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.color.to_android_dataspace(st.width, st.height)
            };
            let weak = Arc::downgrade(self);
            let on_freed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
                if let Some(inst) = weak.upgrade() {
                    inst.dispatch_ready_outputs();
                }
            });
            let img = match self.reader.acquire_next_async(
                dataspace,
                Arc::clone(&self.in_flight_images),
                on_freed,
            ) {
                Ok(Some(img)) => Arc::new(img),
                Ok(None) => break,
                Err(err) => {
                    warn!(
                        "video decoder {}: acquire_next_async failed: {err}",
                        self.id
                    );
                    break;
                }
            };

            let (awaiting, generation, fourcc, color, crop_meta) = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let Some(aw) = st.awaiting_images.pop_front() else {
                    drop(st);
                    drop(img);
                    continue;
                };
                st.sending_outputs += 1;
                let crop_meta = (st.crop_left, st.crop_top, st.crop_width, st.crop_height);
                (aw, st.generation, st.fourcc, st.color, crop_meta)
            };
            // Pipelining: release the next frame to AImageReader immediately now that this frame
            // is acquired, overlapping MediaCodec render with CPU readback / socket send.
            self.dispatch_ready_outputs();

            let img_w = img.width.max(1) as u32;
            let img_h = img.height.max(1) as u32;
            let img_crop_w = (img.crop.right - img.crop.left).max(1) as u32;
            let img_crop_h = (img.crop.bottom - img.crop.top).max(1) as u32;

            let ready = if let Some(cpu_fd) = awaiting.cpu_memfd {
                // CPU-mapped V4L2 capture slot: copy NV12 immediately and drop `img` so the
                // `AImageReader` slot returns right away without starving large V4L2 queues.
                let (sy, suv, uv_off) = match img.copy_nv12_to_fd(cpu_fd.as_fd()) {
                    Ok(dims) => dims,
                    Err(err) => {
                        warn!("video decoder {}: copy_nv12_to_fd failed: {err}", self.id);
                        (img_w, img_w, img_w * img_h)
                    }
                };
                drop(img);
                let stale = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .generation
                    != generation;
                if stale {
                    None
                } else {
                    Some((cpu_fd, 0u32, sy, suv, uv_off, None))
                }
            } else {
                match create_video_token_memfd() {
                    Ok(fd) => {
                        let handle = self.frame_store.insert(Arc::clone(&img));
                        let (stale, prev_handle) = {
                            let mut st = self
                                .state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if st.generation != generation {
                                (true, None)
                            } else {
                                (false, st.active_handles.insert(awaiting.cap_index, handle))
                            }
                        };
                        if stale {
                            self.frame_store.release(handle, None);
                            None
                        } else {
                            if let Some(old) = prev_handle {
                                self.frame_store.release(old, None);
                            }
                            let fence = img.dup_acquire_fence();
                            Some((fd, handle, img_w, img_w, img_w * img_h, fence))
                        }
                    }
                    Err(err) => {
                        warn!("video decoder {}: register frame failed: {err}", self.id);
                        let mut st = self
                            .state
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        if st.generation == generation {
                            st.queued_captures.push_front(QueuedCapture {
                                cap_index: awaiting.cap_index,
                                cpu_memfd: None,
                            });
                        }
                        None
                    }
                }
            };

            if let Some((token_fd, frame_handle, stride_y, stride_uv, uv_offset, fence)) = ready {
                let cw = if crop_meta.2 > 0 {
                    crop_meta.2 as u32
                } else {
                    img_crop_w
                };
                let ch = if crop_meta.3 > 0 {
                    crop_meta.3 as u32
                } else {
                    img_crop_h
                };
                let payload = encode_evt_output_ready(&OutputReadyPayload {
                    cap_index: awaiting.cap_index,
                    frame_handle,
                    width: img_w,
                    height: img_h,
                    stride_y,
                    stride_uv,
                    uv_offset,
                    fourcc,
                    pts_us: awaiting.pts_us,
                    flags: awaiting.flags,
                    crop_left: crop_meta.0.max(0) as u32,
                    crop_top: crop_meta.1.max(0) as u32,
                    crop_width: cw,
                    crop_height: ch,
                    color,
                    has_fence: fence.is_some(),
                });
                let mut fds = Vec::with_capacity(2);
                fds.push(token_fd);
                if let Some(f) = fence {
                    fds.push(f);
                }
                self.send_msg(&payload, fds);
            }

            let emit_eos = {
                let mut st = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                st.sending_outputs = st.sending_outputs.saturating_sub(1);
                st.take_ready_eos()
            };
            if emit_eos {
                self.send_msg(&encode_evt_eos(), Vec::new());
            }
        }
        self.dispatch_ready_outputs();
    }

    pub(super) async fn flush(&self) -> u64 {
        let (new_gen, drained_inputs) = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.generation = st.generation.wrapping_add(1);
            st.idle_mc_inputs.clear();
            st.ready_mc_outputs.clear();
            st.awaiting_images.clear();
            st.eos_pending = false;
            st.eos_sent = false;
            let mut drained = Vec::new();
            while let Some(inp) = st.pending_v4l2_inputs.pop_front() {
                if let Some(idx) = inp.buf_index {
                    drained.push(idx);
                }
            }
            for (_, inp) in st.in_flight_fills.drain() {
                if let Some(idx) = inp.buf_index {
                    drained.push(idx);
                }
            }
            (st.generation, drained)
        };
        for idx in drained_inputs {
            self.send_msg(&encode_evt_input_done(idx, 0), Vec::new());
        }
        if let Err(err) = self
            .bridge
            .request(|request_id| NativeVideoCommand::Flush {
                request_id,
                decoder_id: self.id,
                generation: new_gen,
            })
            .await
        {
            warn!("video decoder {} flush command failed: {err}", self.id);
        }
        let drained = self.reader.drain_stale_images();
        if drained > 0 {
            debug!(
                "video decoder {} flush drained {drained} stale reader images",
                self.id
            );
        }
        new_gen
    }

    pub(super) fn release_all_captures(&self) {
        let handles: Vec<u32> = {
            let mut st = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.ready_mc_outputs.clear();
            st.queued_captures.clear();
            st.awaiting_images.clear();
            st.active_handles.drain().map(|(_, h)| h).collect()
        };
        for h in handles {
            self.frame_store.release(h, None);
        }
    }
}
