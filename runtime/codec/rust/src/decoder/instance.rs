//! Per-decoder state machine pairing V4L2 input/capture queues with async Kotlin `MediaCodec`
//! callbacks and `asl_media::MediaImageReader` zero-copy frame acquisition.

use std::collections::{HashMap, VecDeque};
use std::os::fd::{AsFd, OwnedFd};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use asl_dbus::{Errno, ErrnoError};
use asl_foundation::sync::MutexUnpoisonExt;
use asl_media::ahb_pool::AndroidAhbTransport;
use asl_media::command_bridge::CommandBridge;
use log::{debug, warn};
use tokio::sync::mpsc;

use crate::decoder::bridge::NativeVideoCommand;
use crate::decoder::reader::DecoderImageReader;
use crate::nv12_fd::CaptureMmapCache;
use crate::protocol::{ColorMeta, OutputReadyPayload};
use crate::quota::InstancePermit;
use crate::server::CodecSignal;
use crate::store::{AhbLeaseBroker, LocalFrameStore, StoredFrame, StoredFrameMeta};

pub struct PendingInput {
    pub buf_index: Option<u32>,
    pub fd: Option<OwnedFd>,
    pub offset: u32,
    pub len: u32,
    pub pts_us: i64,
    pub flags: u32,
}

pub struct ReadyOutput {
    pub mc_index: i32,
    pub pts_us: i64,
    pub flags: u32,
}

pub struct QueuedCapture {
    pub cap_index: u32,
    pub cpu_memfd: Option<OwnedFd>,
}

pub struct AwaitingImage {
    pub mc_index: i32,
    pub cap_index: u32,
    pub pts_us: i64,
    pub flags: u32,
    pub cpu_memfd: Option<OwnedFd>,
}

pub struct DecoderState {
    pub generation: u64,
    pub width: i32,
    pub height: i32,
    pub crop_left: i32,
    pub crop_top: i32,
    pub crop_width: i32,
    pub crop_height: i32,
    pub fourcc: u32,
    pub color: ColorMeta,
    pub idle_mc_inputs: VecDeque<i32>,
    pub pending_v4l2_inputs: VecDeque<PendingInput>,
    pub in_flight_fills: HashMap<i32, PendingInput>,
    pub ready_mc_outputs: VecDeque<ReadyOutput>,
    pub queued_captures: VecDeque<QueuedCapture>,
    pub awaiting_images: VecDeque<AwaitingImage>,
    pub sending_outputs: usize,
    pub active_handles: HashMap<u32, u32>,
    pub eos_pending: bool,
    pub eos_sent: bool,
}

impl DecoderState {
    /// Marks EOS as sent and returns `true` once all queued and in-flight outputs have drained.
    pub fn take_ready_eos(&mut self) -> bool {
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

struct DeliveredSlot {
    frame_handle: u32,
    width: u32,
    height: u32,
    stride_y: u32,
    stride_uv: u32,
    uv_offset: u32,
    cropped_to_origin: bool,
    fence: Option<OwnedFd>,
    pool_id: u64,
    buf_id: u64,
    generation: u64,
}

pub struct DecoderInstance {
    pub id: u64,
    pub reader: DecoderImageReader,
    pub in_flight_images: Arc<AtomicUsize>,
    pub signal_tx: mpsc::UnboundedSender<CodecSignal>,
    pub state: Mutex<DecoderState>,
    pub capture_mmaps: CaptureMmapCache,
    pub bridge: Arc<CommandBridge<NativeVideoCommand, Result<(), String>>>,
    pub frame_store: Arc<LocalFrameStore>,
    pub _permit: InstancePermit,
}

impl DecoderInstance {
    pub fn send_signal(&self, sig: CodecSignal) {
        if self.signal_tx.send(sig).is_err() {
            debug!("video decoder {}: client signal channel closed", self.id);
        }
    }

    pub fn dispatch_ready_inputs(&self) {
        let mut to_feed: Vec<(u64, i32)> = Vec::new();
        {
            let mut st = self.state.lock_unpoison();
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

    pub fn dispatch_ready_outputs(&self) {
        let to_release: Option<(u64, i32)> = {
            let mut st = self.state.lock_unpoison();
            let max_imgs = self.reader.max_images;
            // Keep at most one unacquired frame in flight between MediaCodec.releaseOutputBuffer
            // and AImageReader_acquireNextImageAsync so BufferQueue never overwrites unacquired
            // frames.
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

    pub fn handle_image_available(self: &Arc<Self>) {
        while self.in_flight_images.load(Ordering::Acquire) < self.reader.max_images {
            let raw_img = match self.reader.acquire_next_image() {
                Ok(Some(img)) => img,
                Ok(None) => break,
                Err(err) => {
                    warn!(
                        "video decoder {}: acquire_next_image failed: {err}",
                        self.id
                    );
                    break;
                }
            };
            self.process_acquired_image(raw_img);
        }
        self.dispatch_ready_outputs();
    }

    fn process_acquired_image(self: &Arc<Self>, img: asl_media::image_reader::OwnedAImage) {
        let (dataspace, fourcc) = {
            let st = self.state.lock_unpoison();
            (
                st.color.to_android_dataspace(st.width, st.height),
                st.fourcc,
            )
        };
        let ahb = match img.hardware_buffer() {
            Ok(h) => h,
            Err(err) => {
                warn!("video decoder {}: hardware_buffer failed: {err}", self.id);
                drop(img);
                let emit_eos = {
                    let mut st = self.state.lock_unpoison();
                    if let Some(aw) = st.awaiting_images.pop_front() {
                        st.queued_captures.push_front(QueuedCapture {
                            cap_index: aw.cap_index,
                            cpu_memfd: aw.cpu_memfd,
                        });
                    }
                    st.take_ready_eos()
                };
                if emit_eos {
                    self.send_signal(CodecSignal::Eos);
                }
                self.dispatch_ready_outputs();
                return;
            }
        };
        let img_w = img.width().unwrap_or(1).max(1) as u32;
        let img_h = img.height().unwrap_or(1).max(1) as u32;
        let crop = img
            .crop_rect()
            .unwrap_or([0, 0, img_w as i32, img_h as i32]);
        let (pool_id, buf_id, slot_gen) = self.reader.assign_slot_identity(&ahb);
        let weak = Arc::downgrade(self);
        let on_freed: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(inst) = weak.upgrade() {
                inst.dispatch_ready_outputs();
            }
        });
        let frame = Arc::new(StoredFrame::from_aimage(
            img,
            ahb,
            StoredFrameMeta {
                pool_id,
                buf_id,
                generation: slot_gen,
                width: img_w,
                height: img_h,
                crop,
                dataspace,
                fourcc,
                cpu_readable: self.reader.cpu_readable,
            },
            Arc::clone(&self.in_flight_images),
            on_freed,
        ));
        self.deliver_frame(frame);
    }

    fn deliver_frame(self: &Arc<Self>, frame: Arc<StoredFrame>) {
        let (awaiting, generation, fourcc, color, crop_meta) = {
            let mut st = self.state.lock_unpoison();
            let Some(aw) = st.awaiting_images.pop_front() else {
                drop(st);
                drop(frame);
                return;
            };
            st.sending_outputs += 1;
            let crop_meta = (st.crop_left, st.crop_top, st.crop_width, st.crop_height);
            (aw, st.generation, st.fourcc, st.color, crop_meta)
        };
        self.dispatch_ready_outputs();

        let frame_meta = frame.meta;
        match self.prepare_delivery(frame, &awaiting, generation) {
            Ok(Some(slot)) => {
                let [cl, ct, cr, cb] = frame_meta.crop;
                let img_crop_w = (cr - cl).max(1) as u32;
                let img_crop_h = (cb - ct).max(1) as u32;
                let (crop_left, crop_top, crop_width, crop_height) = if slot.cropped_to_origin {
                    (0, 0, slot.width, slot.height)
                } else {
                    (
                        crop_meta.0.max(0) as u32,
                        crop_meta.1.max(0) as u32,
                        if crop_meta.2 > 0 {
                            crop_meta.2 as u32
                        } else {
                            img_crop_w
                        },
                        if crop_meta.3 > 0 {
                            crop_meta.3 as u32
                        } else {
                            img_crop_h
                        },
                    )
                };
                self.send_signal(CodecSignal::OutputReady {
                    payload: OutputReadyPayload {
                        cap_index: awaiting.cap_index,
                        frame_handle: slot.frame_handle,
                        width: slot.width,
                        height: slot.height,
                        stride_y: slot.stride_y,
                        stride_uv: slot.stride_uv,
                        uv_offset: slot.uv_offset,
                        fourcc,
                        pts_us: awaiting.pts_us,
                        flags: awaiting.flags,
                        crop_left,
                        crop_top,
                        crop_width,
                        crop_height,
                        color,
                        pool_id: slot.pool_id,
                        buf_id: slot.buf_id,
                        generation: slot.generation,
                    },
                    fence: slot.fence,
                });
            }
            Ok(None) => {}
            Err(()) => {
                self.send_signal(CodecSignal::Error {
                    error_name: ErrnoError::from(Errno::EIO).error_name().to_owned(),
                });
            }
        }

        let emit_eos = {
            let mut st = self.state.lock_unpoison();
            st.sending_outputs = st.sending_outputs.saturating_sub(1);
            st.take_ready_eos()
        };
        if emit_eos {
            self.send_signal(CodecSignal::Eos);
        }
    }

    fn prepare_delivery(
        &self,
        frame: Arc<StoredFrame>,
        awaiting: &AwaitingImage,
        generation: u64,
    ) -> Result<Option<DeliveredSlot>, ()> {
        let img_w = frame.meta.width;
        let img_h = frame.meta.height;
        if let Some(ref cpu_fd) = awaiting.cpu_memfd {
            let layout = match frame.copy_nv12_to_cached_fd(
                &self.capture_mmaps,
                awaiting.cap_index,
                cpu_fd.as_fd(),
            ) {
                Ok(layout) => layout,
                Err(err) => {
                    warn!(
                        "video decoder {}: copy_nv12_to_cached_fd failed: {err}",
                        self.id
                    );
                    drop(frame);
                    if self.state.lock_unpoison().generation != generation {
                        return Ok(None);
                    }
                    return Err(());
                }
            };
            drop(frame);
            if self.state.lock_unpoison().generation != generation {
                return Ok(None);
            }
            return Ok(Some(DeliveredSlot {
                frame_handle: 0,
                width: layout.width,
                height: layout.height,
                stride_y: layout.stride_y,
                stride_uv: layout.stride_uv,
                uv_offset: layout.uv_offset,
                cropped_to_origin: layout.cropped_to_origin,
                fence: None,
                pool_id: 0,
                buf_id: 0,
                generation: 0,
            }));
        }

        let handle = self.frame_store.insert(Arc::clone(&frame));
        let (stale, prev_handle) = {
            let mut st = self.state.lock_unpoison();
            if st.generation != generation {
                (true, None)
            } else {
                (false, st.active_handles.insert(awaiting.cap_index, handle))
            }
        };
        if stale {
            self.frame_store.release(handle, None);
            return Ok(None);
        }
        if let Some(old) = prev_handle {
            self.frame_store.release(old, None);
        }
        let fence = frame.dup_acquire_fence();
        Ok(Some(DeliveredSlot {
            frame_handle: handle,
            width: img_w,
            height: img_h,
            stride_y: img_w,
            stride_uv: img_w.div_ceil(2).saturating_mul(2),
            uv_offset: img_w.saturating_mul(img_h),
            cropped_to_origin: false,
            fence,
            pool_id: frame.meta.pool_id,
            buf_id: frame.meta.buf_id,
            generation: frame.meta.generation,
        }))
    }

    pub async fn flush(&self) -> u64 {
        let (new_gen, drained_inputs) = {
            let mut st = self.state.lock_unpoison();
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
            self.send_signal(CodecSignal::InputDone {
                buf_index: idx,
                status: 0,
            });
        }
        if let Err(err) = self
            .bridge
            .request(|request_id| NativeVideoCommand::Flush {
                request_id,
                decoder_id: self.id,
                generation: new_gen,
            })
            .await
            .unwrap_or_else(|| Err("video host closed before completing command".to_owned()))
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

    pub fn release_all_captures(&self) {
        let handles: Vec<u32> = {
            let mut st = self.state.lock_unpoison();
            st.ready_mc_outputs.clear();
            st.queued_captures.clear();
            st.awaiting_images.clear();
            st.active_handles.drain().map(|(_, h)| h).collect()
        };
        for h in handles {
            self.frame_store.release(h, None);
        }
        self.capture_mmaps.clear();
    }

    pub fn unregister_pool_buffers(&self, broker: &AhbLeaseBroker<AndroidAhbTransport>) {
        for buf_id in self.reader.registered_buf_ids() {
            broker.unregister_buffer(self.reader.pool_id, buf_id);
        }
    }
}
