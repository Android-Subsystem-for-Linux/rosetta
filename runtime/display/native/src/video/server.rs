//! Bidirectional `AF_UNIX` + `SOCK_SEQPACKET` host video server (`<socketDir>/video`) pairing
//! Sentry's `/dev/video0` V4L2 M2M stateful decoder with Kotlin's coroutine-driven `MediaCodec`
//! controller and NDK `AImageReader` zero-copy output frames.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use log::{info, warn};
use rustix::io::pread;
use rustix::net::{
    AddressFamily, SocketAddrUnix, SocketFlags, SocketType, bind, listen, socket_with,
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::task::JoinHandle;

use super::bridge::{NativeVideoCommand, VideoCommandBridge};
use super::conn::accept_loop;
use super::instance::{DecoderInstance, QueuedCapture, ReadyOutput};
use super::protocol::*;
use super::store::VideoFrameStore;

// Android MediaCodec.BUFFER_FLAG_* constants.
const MC_FLAG_KEY_FRAME: i32 = 1;
const MC_FLAG_CODEC_CONFIG: i32 = 2;
const MC_FLAG_END_OF_STREAM: i32 = 4;

#[derive(Clone, Debug, uniffi::Record)]
pub struct NativeVideoCodecCap {
    pub codec_id: u32,
    pub max_width: u32,
    pub max_height: u32,
    pub flags: u32,
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct NativeVideoInputMeta {
    pub size: i32,
    pub pts_us: i64,
    pub flags: i32,
}

pub struct VideoServer {
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    accept_task: AsyncMutex<Option<JoinHandle<()>>>,
    decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>>,
    bridge: Arc<VideoCommandBridge>,
    frame_store: Arc<VideoFrameStore>,
}

impl VideoServer {
    /// Starts the async `SOCK_SEQPACKET` listener on the active Tokio runtime.
    pub fn start(
        socket_path: PathBuf,
        caps: Vec<CodecCap>,
        frame_store: Arc<VideoFrameStore>,
        bridge: Arc<VideoCommandBridge>,
    ) -> Result<Self, String> {
        let _ = std::fs::remove_file(&socket_path);
        let listener = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|e| format!("video socket(): {e}"))?;
        let addr =
            SocketAddrUnix::new(&socket_path).map_err(|e| format!("video socket addr: {e}"))?;
        bind(&listener, &addr)
            .map_err(|e| format!("video bind({}): {e}", socket_path.display()))?;
        listen(&listener, 16).map_err(|e| format!("video listen(): {e}"))?;

        let (stop_tx, stop_rx) = watch::channel(false);
        let decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let next_id = Arc::new(AtomicU64::new(1));
        let caps = Arc::new(caps);

        let accept_task = tokio::spawn(accept_loop(
            listener,
            stop_rx,
            caps,
            next_id,
            Arc::clone(&decoders),
            Arc::clone(&frame_store),
            Arc::clone(&bridge),
        ));

        info!("VideoServer listening on {}", socket_path.display());
        Ok(Self {
            socket_path,
            stop_tx,
            accept_task: AsyncMutex::new(Some(accept_task)),
            decoders,
            bridge,
            frame_store,
        })
    }

    pub fn fill_input_buffer(
        &self,
        decoder_id: u64,
        mc_index: i32,
        dst: &mut [u8],
    ) -> Option<NativeVideoInputMeta> {
        let inst = {
            let map = self
                .decoders
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.get(&decoder_id).cloned()?
        };
        let input = {
            let mut st = inst
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            st.in_flight_fills.remove(&mc_index)?
        };
        if (input.flags & VIDEO_INPUT_FLAG_EOS) != 0 && input.len == 0 {
            return Some(NativeVideoInputMeta {
                size: 0,
                pts_us: input.pts_us,
                flags: MC_FLAG_END_OF_STREAM,
            });
        }

        let copy_len = (input.len as usize).min(dst.len());
        let mut status = 0i32;
        if let Some(ref fd) = input.fd {
            let mut filled = 0usize;
            while filled < copy_len {
                match pread(
                    fd,
                    &mut dst[filled..copy_len],
                    u64::from(input.offset) + filled as u64,
                ) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(err) => {
                        warn!("video decoder {decoder_id}: pread input failed: {err}");
                        status = -libc::EIO;
                        break;
                    }
                }
            }
            if let Some(buf_idx) = input.buf_index {
                inst.send_msg(&encode_evt_input_done(buf_idx, status), &[]);
            }
            if status != 0 {
                return None;
            }
            let mut mc_flags = 0i32;
            if (input.flags & VIDEO_INPUT_FLAG_KEYFRAME) != 0 {
                mc_flags |= MC_FLAG_KEY_FRAME;
            }
            if (input.flags & VIDEO_INPUT_FLAG_CONFIG) != 0 {
                mc_flags |= MC_FLAG_CODEC_CONFIG;
            }
            if (input.flags & VIDEO_INPUT_FLAG_EOS) != 0 {
                mc_flags |= MC_FLAG_END_OF_STREAM;
            }
            return Some(NativeVideoInputMeta {
                size: filled as i32,
                pts_us: input.pts_us,
                flags: mc_flags,
            });
        }
        None
    }

    pub fn on_input_available(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        let Some(inst) = self
            .decoders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&decoder_id)
            .cloned()
        else {
            return;
        };
        {
            let mut st = inst
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.generation != generation {
                return;
            }
            st.idle_mc_inputs.push_back(mc_index);
        }
        inst.dispatch_ready_inputs();
    }

    pub fn on_output_available(
        &self,
        decoder_id: u64,
        generation: u64,
        mc_index: i32,
        size: i32,
        pts_us: i64,
        flags: i32,
    ) {
        let Some(inst) = self
            .decoders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&decoder_id)
            .cloned()
        else {
            return;
        };
        let is_eos = (flags & MC_FLAG_END_OF_STREAM) != 0;
        if is_eos && size <= 0 {
            self.bridge.send(NativeVideoCommand::ReleaseOutput {
                decoder_id,
                generation,
                mc_index,
                render: false,
            });
            let emit_now = {
                let mut st = inst
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if st.generation != generation {
                    return;
                }
                st.eos_pending = true;
                if st.awaiting_images.is_empty()
                    && st.ready_mc_outputs.is_empty()
                    && st.sending_outputs == 0
                    && !st.eos_sent
                {
                    st.eos_sent = true;
                    true
                } else {
                    false
                }
            };
            if emit_now {
                inst.send_msg(&encode_evt_eos(), &[]);
            }
            return;
        }
        {
            let mut st = inst
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.generation != generation {
                return;
            }
            if is_eos {
                st.eos_pending = true;
            }
            st.ready_mc_outputs.push_back(ReadyOutput {
                mc_index,
                pts_us,
                flags: if (flags & MC_FLAG_KEY_FRAME) != 0 {
                    VIDEO_INPUT_FLAG_KEYFRAME
                } else {
                    0
                },
            });
        }
        inst.dispatch_ready_outputs();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn on_format_changed(
        &self,
        decoder_id: u64,
        generation: u64,
        width: i32,
        height: i32,
        crop_left: i32,
        crop_top: i32,
        crop_width: i32,
        crop_height: i32,
        color_standard: i32,
        color_transfer: i32,
        color_range: i32,
    ) {
        let Some(inst) = self
            .decoders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&decoder_id)
            .cloned()
        else {
            return;
        };
        let payload = {
            let mut st = inst
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.generation != generation {
                return;
            }
            st.width = width.max(1);
            st.height = height.max(1);
            st.crop_left = crop_left.max(0);
            st.crop_top = crop_top.max(0);
            st.crop_width = if crop_width > 0 { crop_width } else { st.width };
            st.crop_height = if crop_height > 0 {
                crop_height
            } else {
                st.height
            };
            st.color = ColorMeta {
                standard: color_standard.max(0) as u32,
                transfer: color_transfer.max(0) as u32,
                range: color_range.max(0) as u32,
            };
            encode_evt_source_change(&SourceChangePayload {
                width: st.width as u32,
                height: st.height as u32,
                crop_left: st.crop_left as u32,
                crop_top: st.crop_top as u32,
                crop_width: st.crop_width as u32,
                crop_height: st.crop_height as u32,
                fourcc: st.fourcc,
                color: st.color,
                min_capture_bufs: 4,
            })
        };
        inst.send_msg(&payload, &[]);
    }

    pub fn on_error(&self, decoder_id: u64, generation: u64, reason: &str) {
        let Some(inst) = self
            .decoders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&decoder_id)
            .cloned()
        else {
            return;
        };
        let stale = inst
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .generation
            != generation;
        if stale {
            return;
        }
        warn!("video decoder {decoder_id} MediaCodec error: {reason}");
        inst.send_msg(&encode_evt_error(-libc::EIO), &[]);
    }

    pub fn on_feed_input_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        let Some(inst) = self
            .decoders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&decoder_id)
            .cloned()
        else {
            return;
        };
        let removed_buf_idx = {
            let mut st = inst
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.generation != generation {
                return;
            }
            st.in_flight_fills
                .remove(&mc_index)
                .and_then(|inp| inp.buf_index)
        };
        if let Some(buf_idx) = removed_buf_idx {
            inst.send_msg(&encode_evt_input_done(buf_idx, -libc::EIO), &[]);
        }
        inst.dispatch_ready_inputs();
    }

    pub fn on_release_output_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
        let Some(inst) = self
            .decoders
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&decoder_id)
            .cloned()
        else {
            return;
        };
        let emit_eos = {
            let mut st = inst
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.generation != generation {
                return;
            }
            if let Some(pos) = st
                .awaiting_images
                .iter()
                .position(|aw| aw.mc_index == mc_index)
                && let Some(aw) = st.awaiting_images.remove(pos)
            {
                st.queued_captures.push_front(QueuedCapture {
                    cap_index: aw.cap_index,
                    cpu_memfd: aw.cpu_memfd,
                });
            }
            let ready_eos = st.eos_pending
                && st.awaiting_images.is_empty()
                && st.ready_mc_outputs.is_empty()
                && st.sending_outputs == 0
                && !st.eos_sent;
            if ready_eos {
                st.eos_sent = true;
            }
            ready_eos
        };
        if emit_eos {
            inst.send_msg(&encode_evt_eos(), &[]);
        }
        inst.dispatch_ready_outputs();
    }

    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.accept_task.lock().await.take() {
            let _ = handle.await;
        }
        let active: Vec<Arc<DecoderInstance>> = {
            let mut map = self
                .decoders
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            map.drain().map(|(_, v)| v).collect()
        };
        for inst in active {
            let _ = self
                .bridge
                .request(|request_id| NativeVideoCommand::Destroy {
                    request_id,
                    decoder_id: inst.id,
                })
                .await;
            inst.release_all_captures();
        }
        self.bridge.close();
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = &self.frame_store;
    }
}

impl Drop for VideoServer {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        self.bridge.close();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}
