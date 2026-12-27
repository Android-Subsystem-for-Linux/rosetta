//! Peer-to-peer D-Bus host codec server (`dev.asl.Codec1` at `<dataDir>/run/codec/video`)
//! uniting `/dev/video32` hardware decode, `/dev/video33` NDK hardware encode, shared local frame
//! storage, cross-process persistent AHB pool leasing, per-owner instance quota, and idle tracking.

#[cfg(target_os = "android")]
mod conn;
#[cfg(target_os = "android")]
mod decoder_ops;
#[cfg(target_os = "android")]
mod encoder_ops;

use std::os::fd::OwnedFd;

use crate::protocol::{OutputReadyPayload, SourceChangePayload};

/// Typed outbound D-Bus signal queued onto a client's signal pump task.
pub enum CodecSignal {
    InputDone {
        buf_index: u32,
        status: i32,
    },
    OutputReady {
        payload: OutputReadyPayload,
        fence: Option<OwnedFd>,
    },
    SourceChange(SourceChangePayload),
    Eos,
    Error {
        error_name: String,
    },
    EncInputDone {
        buf_index: u32,
        status: i32,
        release_fence: Option<OwnedFd>,
    },
    EncOutputReady {
        cap_index: u32,
        bytes_used: u32,
        flags: u32,
        pts_us: i64,
    },
}

#[cfg(target_os = "android")]
mod android_server {
    use std::collections::HashMap;
    use std::os::fd::{AsFd, BorrowedFd};
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU64;
    use std::sync::{Arc, Mutex, OnceLock, Weak};
    use std::time::Duration;

    use asl_dbus::{AuthMode, Errno, ErrnoError, P2pDbusServer};
    use asl_dbus_contracts::codec::CODEC_OBJECT_PATH;
    use asl_foundation::sync::MutexUnpoisonExt;
    use asl_media::ahb_pool::{AhbPoolReceiver, AndroidAhbTransport};
    use asl_media::command_bridge::CommandBridge;
    use asl_media::egl_blitter::AhbCacheKey;
    use asl_ndk_compat::ahb::OwnedAhb;
    use log::{info, warn};
    use rustix::io::{Errno as RustixErrno, pread};
    use tokio::sync::mpsc;

    use crate::ahb_inbox::AhbFrameInbox;
    use crate::decoder::bridge::NativeVideoCommand;
    use crate::decoder::instance::{DecoderInstance, QueuedCapture, ReadyOutput};
    use crate::encoder::instance::EncoderInstance;
    use crate::protocol::{
        ColorMeta, NativeCodecEvent, NativeVideoCodecCap, NativeVideoEncoderCap,
        NativeVideoInputMeta, SourceChangePayload, VIDEO_INPUT_FLAG_CONFIG, VIDEO_INPUT_FLAG_EOS,
        VIDEO_INPUT_FLAG_KEYFRAME,
    };
    use crate::quota::{InstanceQuota, MAX_INSTANCES_PER_OWNER};
    use crate::store::{AhbLeaseBroker, LocalFrameStore};

    use super::CodecSignal;
    use super::conn::{CodecClientHandler, ServerShared};

    // Android MediaCodec.BUFFER_FLAG_* constants.
    const MC_FLAG_KEY_FRAME: i32 = 1;
    const MC_FLAG_CODEC_CONFIG: i32 = 2;
    const MC_FLAG_END_OF_STREAM: i32 = 4;

    pub struct CodecServer {
        dbus_server: P2pDbusServer,
        shared: Arc<ServerShared>,
    }

    impl CodecServer {
        /// Starts the async P2P D-Bus codec server on the active Tokio runtime.
        pub fn start(
            socket_path: PathBuf,
            decoder_caps: Vec<NativeVideoCodecCap>,
            encoder_caps: Vec<NativeVideoEncoderCap>,
            bridge: Arc<CommandBridge<NativeVideoCommand, Result<(), String>>>,
            events_tx: mpsc::UnboundedSender<NativeCodecEvent>,
        ) -> Result<Self, String> {
            let transport = Arc::new(AndroidAhbTransport);
            let frame_store = Arc::new(LocalFrameStore::new());
            let ahb_broker = Arc::new(AhbLeaseBroker::new(Arc::clone(&transport)));
            let ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>> = Arc::new(AhbFrameInbox::new());
            let decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let encoders: Arc<Mutex<HashMap<u64, Arc<EncoderInstance>>>> =
                Arc::new(Mutex::new(HashMap::new()));
            let ahb_receiver =
                build_ahb_receiver(transport, Arc::clone(&ahb_inbox), Arc::clone(&encoders));

            let quota = InstanceQuota::new(MAX_INSTANCES_PER_OWNER, Some(events_tx));
            let shared = Arc::new(ServerShared {
                decoder_caps: Arc::new(decoder_caps),
                encoder_caps: Arc::new(encoder_caps),
                next_id: AtomicU64::new(1),
                conn_seq: AtomicU64::new(1),
                decoders,
                encoders,
                frame_store,
                ahb_broker,
                ahb_receiver,
                ahb_inbox,
                bridge,
                quota,
            });

            let display_path = socket_path.display().to_string();
            let handler = Arc::new(CodecClientHandler {
                shared: Arc::clone(&shared),
            });
            let dbus_server = P2pDbusServer::start(
                socket_path,
                AuthMode::External,
                CODEC_OBJECT_PATH,
                &tokio::runtime::Handle::current(),
                handler,
            )
            .map_err(|e| format!("start CodecServer P2P D-Bus {display_path}: {e}"))?;

            info!("CodecServer P2P D-Bus listening on {display_path}");
            Ok(Self {
                dbus_server,
                shared,
            })
        }

        pub fn is_idle(&self) -> bool {
            self.shared.quota.is_idle()
        }

        fn get_decoder(&self, decoder_id: u64) -> Option<Arc<DecoderInstance>> {
            self.shared
                .decoders
                .lock_unpoison()
                .get(&decoder_id)
                .cloned()
        }

        pub fn fill_input_buffer(
            &self,
            decoder_id: u64,
            mc_index: i32,
            dst: &mut [u8],
        ) -> Option<NativeVideoInputMeta> {
            let inst = self.get_decoder(decoder_id)?;
            let input = inst
                .state
                .lock_unpoison()
                .in_flight_fills
                .remove(&mc_index)?;
            if (input.flags & VIDEO_INPUT_FLAG_EOS) != 0 && input.len == 0 {
                return Some(NativeVideoInputMeta {
                    size: 0,
                    pts_us: input.pts_us,
                    flags: MC_FLAG_END_OF_STREAM,
                });
            }

            if (input.len as usize) > dst.len() {
                warn!(
                    "video decoder {decoder_id}: input ({} bytes) exceeds MediaCodec buffer ({} bytes)",
                    input.len,
                    dst.len()
                );
                if let Some(buf_idx) = input.buf_index {
                    inst.send_signal(CodecSignal::InputDone {
                        buf_index: buf_idx,
                        status: -libc::EINVAL,
                    });
                }
                return None;
            }

            let copy_len = input.len as usize;
            let Some(ref fd) = input.fd else {
                if let Some(buf_idx) = input.buf_index {
                    inst.send_signal(CodecSignal::InputDone {
                        buf_index: buf_idx,
                        status: -libc::EINVAL,
                    });
                }
                return None;
            };
            let (filled, status) =
                match pread_all_or_eof(fd.as_fd(), &mut dst[..copy_len], u64::from(input.offset)) {
                    Ok(n) => (n, 0),
                    Err(err) => {
                        warn!("video decoder {decoder_id}: pread input failed: {err}");
                        (0, -libc::EIO)
                    }
                };
            if let Some(buf_idx) = input.buf_index {
                inst.send_signal(CodecSignal::InputDone {
                    buf_index: buf_idx,
                    status,
                });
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
            Some(NativeVideoInputMeta {
                size: filled as i32,
                pts_us: input.pts_us,
                flags: mc_flags,
            })
        }

        pub fn on_input_available(&self, decoder_id: u64, generation: u64, mc_index: i32) {
            let Some(inst) = self.get_decoder(decoder_id) else {
                return;
            };
            {
                let mut st = inst.state.lock_unpoison();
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
            let Some(inst) = self.get_decoder(decoder_id) else {
                return;
            };
            let is_eos = (flags & MC_FLAG_END_OF_STREAM) != 0;
            if is_eos && size <= 0 {
                self.shared.bridge.send(NativeVideoCommand::ReleaseOutput {
                    decoder_id,
                    generation,
                    mc_index,
                    render: false,
                });
                let emit_now = {
                    let mut st = inst.state.lock_unpoison();
                    if st.generation != generation {
                        return;
                    }
                    st.eos_pending = true;
                    st.take_ready_eos()
                };
                if emit_now {
                    inst.send_signal(CodecSignal::Eos);
                }
                return;
            }
            {
                let mut st = inst.state.lock_unpoison();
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

        #[allow(
            clippy::too_many_arguments,
            reason = "mirrors MediaFormat callback dimensions, crop, and color metadata"
        )]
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
            let Some(inst) = self.get_decoder(decoder_id) else {
                return;
            };
            let payload = {
                let mut st = inst.state.lock_unpoison();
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
                SourceChangePayload {
                    width: st.width as u32,
                    height: st.height as u32,
                    crop_left: st.crop_left as u32,
                    crop_top: st.crop_top as u32,
                    crop_width: st.crop_width as u32,
                    crop_height: st.crop_height as u32,
                    fourcc: st.fourcc,
                    color: st.color,
                    min_capture_bufs: 4,
                }
            };
            inst.send_signal(CodecSignal::SourceChange(payload));
        }

        pub fn on_error(&self, decoder_id: u64, generation: u64, reason: &str) {
            let Some(inst) = self.get_decoder(decoder_id) else {
                return;
            };
            if inst.state.lock_unpoison().generation != generation {
                return;
            }
            warn!("video decoder {decoder_id} MediaCodec error: {reason}");
            inst.send_signal(CodecSignal::Error {
                error_name: ErrnoError::from(Errno::EIO).error_name().to_owned(),
            });
        }

        pub fn on_feed_input_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
            let Some(inst) = self.get_decoder(decoder_id) else {
                return;
            };
            let removed_buf_idx = {
                let mut st = inst.state.lock_unpoison();
                if st.generation != generation {
                    return;
                }
                let buf_idx = st
                    .in_flight_fills
                    .remove(&mc_index)
                    .and_then(|inp| inp.buf_index);
                if !st.idle_mc_inputs.contains(&mc_index) {
                    st.idle_mc_inputs.push_back(mc_index);
                }
                buf_idx
            };
            if let Some(buf_idx) = removed_buf_idx {
                inst.send_signal(CodecSignal::InputDone {
                    buf_index: buf_idx,
                    status: -libc::EIO,
                });
            }
            inst.dispatch_ready_inputs();
        }

        pub fn on_release_output_failed(&self, decoder_id: u64, generation: u64, mc_index: i32) {
            let Some(inst) = self.get_decoder(decoder_id) else {
                return;
            };
            let emit_eos = {
                let mut st = inst.state.lock_unpoison();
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
                st.take_ready_eos()
            };
            if emit_eos {
                inst.send_signal(CodecSignal::Eos);
            }
            inst.dispatch_ready_outputs();
        }

        pub async fn shutdown(&self) {
            const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
            self.shared.ahb_inbox.close();
            if tokio::time::timeout(SHUTDOWN_TIMEOUT, self.dbus_server.shutdown())
                .await
                .is_err()
            {
                warn!("CodecServer P2P D-Bus shutdown timed out");
            }

            // Keep `bridge` open while draining active decoders so `VideoDecoderHost` stops and
            // releases `MediaCodec` + `Surface` and every `AImageReader` closes cleanly BEFORE
            // `bridge.close()` tears down the Kotlin command loop.
            let active_decoders: Vec<Arc<DecoderInstance>> = self
                .shared
                .decoders
                .lock_unpoison()
                .drain()
                .map(|(_, v)| v)
                .collect();
            for inst in active_decoders {
                let destroy_res = tokio::time::timeout(
                    SHUTDOWN_TIMEOUT,
                    self.shared
                        .bridge
                        .request(|request_id| NativeVideoCommand::Destroy {
                            request_id,
                            decoder_id: inst.id,
                        }),
                )
                .await;
                inst.release_all_captures();
                inst.unregister_pool_buffers(&self.shared.ahb_broker);
                if destroy_res.is_err() {
                    warn!(
                        "CodecServer decoder {} Destroy timed out during shutdown; quarantining instance to prevent ANativeWindow UAF",
                        inst.id
                    );
                    static QUARANTINED_DECODERS: OnceLock<Mutex<Vec<Arc<DecoderInstance>>>> =
                        OnceLock::new();
                    QUARANTINED_DECODERS
                        .get_or_init(|| Mutex::new(Vec::new()))
                        .lock_unpoison()
                        .push(inst);
                } else {
                    drop(inst);
                }
            }

            let active_encoders: Vec<Arc<EncoderInstance>> = self
                .shared
                .encoders
                .lock_unpoison()
                .drain()
                .map(|(_, v)| v)
                .collect();
            for enc in active_encoders {
                enc.destroy().await;
            }

            self.shared.bridge.close();
            self.shared.quota.close_events();
        }
    }

    impl Drop for CodecServer {
        fn drop(&mut self) {
            self.shared.ahb_inbox.close();
            self.shared.bridge.close();
            self.shared.quota.close_events();
        }
    }

    /// Reads up to `dst.len()` bytes from `fd` starting at `offset`, retrying on `EINTR` and
    /// stopping cleanly on short EOF.
    fn pread_all_or_eof(
        fd: BorrowedFd<'_>,
        dst: &mut [u8],
        offset: u64,
    ) -> Result<usize, RustixErrno> {
        let mut filled = 0usize;
        while filled < dst.len() {
            match pread(fd, &mut dst[filled..], offset + filled as u64) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(RustixErrno::INTR) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(filled)
    }

    type AhbCacheKeyMap = Arc<Mutex<HashMap<(u64, u64, u64), AhbCacheKey>>>;

    fn build_ahb_receiver(
        transport: Arc<AndroidAhbTransport>,
        ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>>,
        encoders: Arc<Mutex<HashMap<u64, Arc<EncoderInstance>>>>,
    ) -> Arc<AhbPoolReceiver<AndroidAhbTransport>> {
        let ahb_cache_keys: AhbCacheKeyMap = Arc::new(Mutex::new(HashMap::new()));
        let receiver_weak_slot: Arc<OnceLock<Weak<AhbPoolReceiver<AndroidAhbTransport>>>> =
            Arc::new(OnceLock::new());

        let inbox_frame = Arc::clone(&ahb_inbox);
        let keys_frame = Arc::clone(&ahb_cache_keys);
        let rx_weak_frame = Arc::clone(&receiver_weak_slot);
        let inbox_evict = ahb_inbox;
        let keys_evict = ahb_cache_keys;

        let receiver = Arc::new(AhbPoolReceiver::new(
            transport,
            move |frame| {
                let cache_key = AhbCacheKey::from_ahb(&frame.handle);
                keys_frame.lock_unpoison().insert(
                    (frame.peer_channel_id, frame.pool_id, frame.buf_id),
                    cache_key,
                );
                if let Some(evicted) = inbox_frame.push(frame)
                    && let Some(rx) = rx_weak_frame.get().and_then(Weak::upgrade)
                {
                    let _ = rx.release_lease(
                        evicted.peer_channel_id,
                        evicted.pool_id,
                        evicted.buf_id,
                        evicted.generation,
                        None,
                    );
                }
            },
            move |peer_channel_id, pool_id, buf_id| {
                inbox_evict.purge_buffer(peer_channel_id, pool_id, buf_id);
                if let Some(cache_key) =
                    keys_evict
                        .lock_unpoison()
                        .remove(&(peer_channel_id, pool_id, buf_id))
                {
                    let snapshot: Vec<Arc<EncoderInstance>> =
                        encoders.lock_unpoison().values().cloned().collect();
                    for enc in snapshot {
                        enc.evict_ahb_cache(cache_key);
                    }
                }
            },
        ));
        let _ = receiver_weak_slot.set(Arc::downgrade(&receiver));
        receiver
    }
}

#[cfg(target_os = "android")]
pub use android_server::CodecServer;
