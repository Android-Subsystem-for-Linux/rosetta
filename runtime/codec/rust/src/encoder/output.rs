//! Asynchronous bitstream output pairing task for hardware encoders, including mandatory
//! CSD (SPS/PPS/VPS) caching & keyframe prepending and EOS ordering.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use asl_dbus::{Errno, ErrnoError};
use asl_foundation::sync::MutexUnpoisonExt;
use asl_media::mmap::RawMmap;
use log::{debug, warn};
use ndk_sys::{
    AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG, AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM,
    AMEDIACODEC_BUFFER_FLAG_KEY_FRAME,
};
use tokio::sync::{mpsc, oneshot};

use crate::encoder::format::compose_encoder_output;
use crate::encoder::ndk_codec::{EncoderCallbackEvent, OwnedMediaCodec};
use crate::protocol::{
    ENC_OUTPUT_FLAG_CODEC_CONFIG, ENC_OUTPUT_FLAG_EOS, ENC_OUTPUT_FLAG_KEYFRAME,
};
use crate::server::CodecSignal;

/// Pre-registered writable `V4L2_MEMORY_MMAP` encoder bitstream capture slot.
pub struct RegisteredCaptureSlot {
    pub mmap: Mutex<RawMmap>,
}

pub struct QueuedCapture {
    pub cap_index: u32,
    pub slot: Arc<RegisteredCaptureSlot>,
}

pub enum OutputTaskCmd {
    QueueCapture(QueuedCapture),
    PauseForFlush(oneshot::Sender<()>),
    DrainAndResumeForStart(oneshot::Sender<()>),
    Stop,
}

struct ReadyBitstream {
    index: i32,
    offset: i32,
    size: i32,
    pts_us: i64,
    flags: u32,
}

pub async fn run_output_task(
    encoder_id: u64,
    codec: Arc<OwnedMediaCodec>,
    prepend_sps_pps: bool,
    mut cb_rx: mpsc::UnboundedReceiver<EncoderCallbackEvent>,
    mut cmd_rx: mpsc::UnboundedReceiver<OutputTaskCmd>,
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
) {
    let mut state = OutputLoopState {
        encoder_id,
        codec,
        prepend_sps_pps,
        signal_tx,
        cached_csd: Vec::new(),
        ready_outputs: VecDeque::new(),
        queued_captures: VecDeque::new(),
        paused_for_flush: false,
        eos_pending: false,
        eos_sent: false,
    };

    loop {
        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => match cmd {
                Some(OutputTaskCmd::QueueCapture(cap)) => {
                    if !state.paused_for_flush {
                        state.queued_captures.push_back(cap);
                        state.deliver_paired();
                    }
                }
                Some(OutputTaskCmd::PauseForFlush(ack)) => {
                    state.paused_for_flush = true;
                    state.ready_outputs.clear();
                    state.queued_captures.clear();
                    state.eos_pending = false;
                    state.eos_sent = false;
                    let _ = ack.send(());
                }
                Some(OutputTaskCmd::DrainAndResumeForStart(ack)) => {
                    // Drain any pre-flush stale callback notifications BEFORE `AMediaCodec_start()`
                    // fires so fresh post-flush CSD/keyframe callbacks are never discarded.
                    while cb_rx.try_recv().is_ok() {}
                    state.paused_for_flush = false;
                    let _ = ack.send(());
                }
                Some(OutputTaskCmd::Stop) | None => break,
            },
            ev = cb_rx.recv() => match ev {
                Some(event) => {
                    if !state.paused_for_flush {
                        state.handle_callback(event);
                    }
                }
                None => break,
            },
        }
    }
}

struct OutputLoopState {
    encoder_id: u64,
    codec: Arc<OwnedMediaCodec>,
    prepend_sps_pps: bool,
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
    cached_csd: Vec<u8>,
    ready_outputs: VecDeque<ReadyBitstream>,
    queued_captures: VecDeque<QueuedCapture>,
    paused_for_flush: bool,
    eos_pending: bool,
    eos_sent: bool,
}

impl OutputLoopState {
    fn maybe_emit_eos(&mut self) {
        if self.eos_pending && self.ready_outputs.is_empty() && !self.eos_sent {
            self.eos_sent = true;
            let _ = self.signal_tx.send(CodecSignal::Eos);
        }
    }

    fn handle_callback(&mut self, event: EncoderCallbackEvent) {
        match event {
            EncoderCallbackEvent::OutputAvailable {
                index,
                offset,
                size,
                pts_us,
                flags,
            } => {
                let is_csd = (flags & AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG) != 0;
                let is_kf = (flags & AMEDIACODEC_BUFFER_FLAG_KEY_FRAME) != 0;
                let is_eos = (flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) != 0;

                if is_csd && size > 0 && self.prepend_sps_pps {
                    if let Ok(csd_bytes) =
                        self.codec
                            .with_output_buffer(index, offset, size, <[u8]>::to_vec)
                    {
                        self.cached_csd = csd_bytes;
                    }
                    // When prepending SPS/PPS to every IDR, absorb standalone CODEC_CONFIG buffers
                    // immediately without consuming a guest capture slot.
                    if !is_kf && !is_eos {
                        self.codec.release_output_buffer(index);
                        return;
                    }
                }

                if is_eos && size <= 0 {
                    self.codec.release_output_buffer(index);
                    self.eos_pending = true;
                    self.maybe_emit_eos();
                    return;
                }

                self.ready_outputs.push_back(ReadyBitstream {
                    index,
                    offset,
                    size,
                    pts_us,
                    flags,
                });
                self.deliver_paired();
            }
            EncoderCallbackEvent::FormatChanged => {
                debug!("encoder {}: output format changed", self.encoder_id);
            }
            EncoderCallbackEvent::Error {
                status,
                action_code,
                detail,
            } => {
                warn!(
                    "encoder {} async AMediaCodec error (status={status}, action={action_code}): {detail}",
                    self.encoder_id
                );
                let _ = self.signal_tx.send(CodecSignal::Error {
                    error_name: ErrnoError::from(Errno::EIO).error_name().to_owned(),
                });
            }
        }
    }

    fn deliver_paired(&mut self) {
        while !self.ready_outputs.is_empty() && !self.queued_captures.is_empty() {
            let out = self.ready_outputs.pop_front().expect("checked non-empty");
            let cap = self.queued_captures.pop_front().expect("checked non-empty");

            let is_kf = (out.flags & AMEDIACODEC_BUFFER_FLAG_KEY_FRAME) != 0;
            let is_csd = (out.flags & AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG) != 0;
            let is_eos = (out.flags & AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM) != 0;

            let mut wire_flags = 0u32;
            if is_kf {
                wire_flags |= ENC_OUTPUT_FLAG_KEYFRAME;
            }
            if is_csd {
                wire_flags |= ENC_OUTPUT_FLAG_CODEC_CONFIG;
            }
            if is_eos {
                wire_flags |= ENC_OUTPUT_FLAG_EOS;
                self.eos_sent = true;
            }

            let copy_res = {
                let mut map = cap.slot.mmap.lock_unpoison();
                let dst = map.as_mut_slice();
                self.codec
                    .with_output_buffer(out.index, out.offset, out.size, |src| {
                        compose_encoder_output(
                            &self.cached_csd,
                            src,
                            is_kf,
                            self.prepend_sps_pps,
                            dst,
                        )
                    })
            };
            self.codec.release_output_buffer(out.index);

            match copy_res {
                Ok(Ok(written)) => {
                    let _ = self.signal_tx.send(CodecSignal::EncOutputReady {
                        cap_index: cap.cap_index,
                        bytes_used: written as u32,
                        flags: wire_flags,
                        pts_us: out.pts_us,
                    });
                }
                Ok(Err(needed)) => {
                    warn!(
                        "encoder {} output buffer overflow (needed={needed} bytes)",
                        self.encoder_id
                    );
                    let _ = self.signal_tx.send(CodecSignal::Error {
                        error_name: ErrnoError::from(Errno::ENOSPC).error_name().to_owned(),
                    });
                }
                Err(err) => {
                    warn!(
                        "encoder {} read output buffer failed: {err}",
                        self.encoder_id
                    );
                    let _ = self.signal_tx.send(CodecSignal::Error {
                        error_name: ErrnoError::from(Errno::EIO).error_name().to_owned(),
                    });
                }
            }
        }
        self.maybe_emit_eos();
    }
}
