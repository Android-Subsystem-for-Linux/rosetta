//! Per-client `dev.asl.Codec1` P2P D-Bus handler, signal pump, and cross-process
//! persistent AHB pool brokering (`AttachAhbConsumer`, `AttachAhbProducer`, `LeaseFrame`).

use std::collections::HashMap;
use std::future::Future;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asl_dbus::{
    ClientHandler, Errno, ErrnoError, errno_to_dbus, io_err_to_dbus, opt_fd_to_vec, vec_to_opt_fd,
};
use asl_dbus_contracts::codec::{
    CODEC_OBJECT_PATH, CodecInterface, CodecService, ColorWire, DecoderCapWire, EncGeometryWire,
    EncRateCtrlWire, EncoderCapWire,
};
use asl_media::ahb_pool::{AhbPoolReceiver, AndroidAhbTransport};
use asl_media::command_bridge::CommandBridge;
use asl_ndk_compat::ahb::OwnedAhb;
use log::warn;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;
use zbus::{Connection, OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

use crate::ahb_inbox::AhbFrameInbox;
use crate::decoder::bridge::NativeVideoCommand;
use crate::decoder::instance::DecoderInstance;
use crate::encoder::instance::EncoderInstance;
use crate::protocol::{
    EncCreateParams, EncQueueInputParams, EncSetParams, NativeVideoCodecCap, NativeVideoEncoderCap,
};
use crate::quota::{ConnectionPermit, InstanceQuota};
use crate::server::CodecSignal;
use crate::store::{AhbLeaseBroker, LocalFrameStore};

use super::decoder_ops::{
    create_decoder, destroy_decoder, drain_decoder, queue_decoder_capture, queue_decoder_input,
    read_stored_frame, release_capture_slot,
};
use super::encoder_ops::{create_encoder, destroy_encoder, queue_encoder_input};

pub(super) struct ServerShared {
    pub decoder_caps: Arc<Vec<NativeVideoCodecCap>>,
    pub encoder_caps: Arc<Vec<NativeVideoEncoderCap>>,
    pub next_id: AtomicU64,
    pub conn_seq: AtomicU64,
    pub decoders: Arc<Mutex<HashMap<u64, Arc<DecoderInstance>>>>,
    pub encoders: Arc<Mutex<HashMap<u64, Arc<EncoderInstance>>>>,
    pub frame_store: Arc<LocalFrameStore>,
    pub ahb_broker: Arc<AhbLeaseBroker<AndroidAhbTransport>>,
    pub ahb_receiver: Arc<AhbPoolReceiver<AndroidAhbTransport>>,
    pub ahb_inbox: Arc<AhbFrameInbox<OwnedAhb>>,
    pub bridge: Arc<CommandBridge<NativeVideoCommand, Result<(), String>>>,
    pub quota: Arc<InstanceQuota>,
}

pub(super) struct ClientInstances {
    pub active_decoder: Option<Arc<DecoderInstance>>,
    pub active_encoder: Option<Arc<EncoderInstance>>,
}

struct CodecClientService {
    shared: Arc<ServerShared>,
    owner_id: u64,
    signal_tx: mpsc::UnboundedSender<CodecSignal>,
    instances: Arc<AsyncMutex<ClientInstances>>,
}

#[async_trait::async_trait]
impl CodecService for CodecClientService {
    async fn query_caps(&self) -> asl_dbus::Result<Vec<DecoderCapWire>> {
        Ok(self
            .shared
            .decoder_caps
            .iter()
            .copied()
            .map(NativeVideoCodecCap::to_wire)
            .collect())
    }

    async fn create(
        &self,
        codec_id: u32,
        width: u32,
        height: u32,
        pool_size: u32,
        flags: u32,
    ) -> asl_dbus::Result<()> {
        let mut insts = self.instances.lock().await;
        if let Some(old) = insts.active_decoder.take() {
            destroy_decoder(&old, &self.shared).await;
        }
        let dec = create_decoder(
            codec_id,
            width,
            height,
            pool_size,
            flags,
            self.owner_id,
            &self.shared,
            self.signal_tx.clone(),
        )
        .await?;
        insts.active_decoder = Some(dec);
        Ok(())
    }

    async fn queue_input(
        &self,
        buf_index: u32,
        offset: u32,
        length: u32,
        flags: u32,
        pts_us: i64,
        memfd: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()> {
        let fd = vec_to_opt_fd(memfd)?;
        let dec = self.instances.lock().await.active_decoder.clone();
        let Some(inst) = dec else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        queue_decoder_input(&inst, buf_index, offset, length, flags, pts_us, fd);
        Ok(())
    }

    async fn queue_capture(
        &self,
        cap_index: u32,
        cpu_memfd: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()> {
        let fd = vec_to_opt_fd(cpu_memfd)?;
        let dec = self.instances.lock().await.active_decoder.clone();
        let Some(inst) = dec else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        queue_decoder_capture(&inst, cap_index, fd);
        Ok(())
    }

    async fn release_capture(&self, cap_index: u32) -> asl_dbus::Result<()> {
        let dec = self.instances.lock().await.active_decoder.clone();
        if let Some(inst) = dec {
            release_capture_slot(&inst, &self.shared.frame_store, cap_index);
        }
        Ok(())
    }

    async fn flush(&self) -> asl_dbus::Result<()> {
        let dec = self.instances.lock().await.active_decoder.clone();
        let Some(inst) = dec else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        inst.flush().await;
        Ok(())
    }

    async fn drain(&self) -> asl_dbus::Result<()> {
        let dec = self.instances.lock().await.active_decoder.clone();
        let Some(inst) = dec else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        drain_decoder(&inst);
        Ok(())
    }

    async fn read_frame(&self, frame_handle: u32, dst_fd: ZbusOwnedFd) -> asl_dbus::Result<()> {
        read_stored_frame(
            &self.shared.frame_store,
            frame_handle,
            OwnedFd::from(dst_fd),
        )
        .await
    }

    async fn destroy(&self) -> asl_dbus::Result<()> {
        let old = self.instances.lock().await.active_decoder.take();
        if let Some(dec) = old {
            destroy_decoder(&dec, &self.shared).await;
        }
        Ok(())
    }

    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.shared
            .ahb_broker
            .add_peer(OwnedFd::from(ctrl_fd), OwnedFd::from(side_fd))
            .map_err(|err| {
                warn!("codec attach AHB consumer failed: {err}");
                io_err_to_dbus(&err)
            })
    }

    async fn attach_ahb_producer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.shared
            .ahb_receiver
            .add_peer(OwnedFd::from(ctrl_fd), OwnedFd::from(side_fd))
            .map_err(|err| {
                warn!("codec attach AHB producer failed: {err}");
                io_err_to_dbus(&err)
            })
    }

    async fn lease_frame(
        &self,
        frame_handle: u32,
        peer_id: u64,
    ) -> asl_dbus::Result<(u64, u64, u64)> {
        let Some(frame) = self.shared.frame_store.get(frame_handle) else {
            return Err(errno_to_dbus(Errno::ENOENT));
        };
        self.shared
            .ahb_broker
            .lease_frame(peer_id, &frame)
            .map_err(|neg_errno| ErrnoError::from_raw(neg_errno, "lease_frame failed"))
    }

    async fn enc_query_caps(&self) -> asl_dbus::Result<Vec<EncoderCapWire>> {
        Ok(self
            .shared
            .encoder_caps
            .iter()
            .map(NativeVideoEncoderCap::to_wire)
            .collect())
    }

    async fn enc_create(
        &self,
        codec_id: u32,
        pixfmt: u32,
        geometry: EncGeometryWire,
        rate_ctrl: EncRateCtrlWire,
        color: ColorWire,
    ) -> asl_dbus::Result<()> {
        let mut insts = self.instances.lock().await;
        if let Some(old) = insts.active_encoder.take() {
            destroy_encoder(&old, &self.shared).await;
        }
        let params = EncCreateParams {
            codec_id,
            pixfmt,
            width: geometry.0,
            height: geometry.1,
            stride_y: geometry.2,
            stride_uv: geometry.3,
            uv_offset: geometry.4,
            bitrate: rate_ctrl.0,
            bitrate_mode: rate_ctrl.1,
            fps_num: rate_ctrl.2,
            fps_den: rate_ctrl.3,
            gop_size: rate_ctrl.4,
            profile: rate_ctrl.5,
            level: rate_ctrl.6,
            prepend_sps_pps: rate_ctrl.7,
            color_standard: color.0,
            color_transfer: color.1,
            color_range: color.2,
        };
        let enc = create_encoder(&params, self.owner_id, &self.shared, self.signal_tx.clone())?;
        insts.active_encoder = Some(enc);
        Ok(())
    }

    async fn enc_register_output_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let Some(enc) = enc else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        let owned = OwnedFd::from(memfd);
        status_to_dbus(enc.register_output_slot(slot_index, size, &owned))
    }

    async fn enc_register_capture_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let Some(enc) = enc else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        let owned = OwnedFd::from(memfd);
        status_to_dbus(enc.register_capture_slot(slot_index, size, &owned))
    }

    async fn enc_queue_input(
        &self,
        buf_index: u32,
        input_kind: u32,
        length: u32,
        stride_y: u32,
        stride_uv: u32,
        uv_offset: u32,
        pixfmt: u32,
        flags: u32,
        pts_us: i64,
        local_frame_handle: u32,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        data_offset: u32,
        fds: Vec<ZbusOwnedFd>,
    ) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let params = EncQueueInputParams {
            buf_index,
            input_kind,
            length,
            data_offset,
            stride_y,
            stride_uv,
            uv_offset,
            pixfmt,
            flags,
            pts_us,
            local_frame_handle,
            peer_channel_id,
            pool_id,
            buf_id,
            generation,
        };
        let owned_fds: Vec<OwnedFd> = fds.into_iter().map(OwnedFd::from).collect();
        queue_encoder_input(enc.as_deref(), &params, owned_fds, &self.signal_tx);
        Ok(())
    }

    async fn enc_queue_capture(&self, cap_index: u32) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let Some(enc) = enc else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        status_to_dbus(enc.queue_capture(cap_index))
    }

    async fn enc_set_params(
        &self,
        mask: u32,
        bitrate: u32,
        force_keyframe: u32,
        fps_num: u32,
        fps_den: u32,
    ) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let Some(enc) = enc else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        let params = EncSetParams {
            mask,
            bitrate,
            force_keyframe,
            fps_num,
            fps_den,
        };
        status_to_dbus(enc.set_params(&params))
    }

    async fn enc_drain(&self) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let Some(enc) = enc else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        status_to_dbus(enc.drain().await)
    }

    async fn enc_flush(&self) -> asl_dbus::Result<()> {
        let enc = self.instances.lock().await.active_encoder.clone();
        let Some(enc) = enc else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        status_to_dbus(enc.flush().await)
    }

    async fn enc_destroy(&self) -> asl_dbus::Result<()> {
        let old = self.instances.lock().await.active_encoder.take();
        if let Some(enc) = old {
            destroy_encoder(&enc, &self.shared).await;
        }
        Ok(())
    }
}

pub(super) struct CodecClientGuard {
    _conn_permit: ConnectionPermit,
    instances: Arc<AsyncMutex<ClientInstances>>,
    signal_rx: Option<mpsc::UnboundedReceiver<CodecSignal>>,
    stop_rx: watch::Receiver<bool>,
    pump_task: Option<JoinHandle<()>>,
}

pub(super) struct CodecClientHandler {
    pub shared: Arc<ServerShared>,
}

impl ClientHandler for CodecClientHandler {
    type Iface = CodecInterface;
    type Guard = CodecClientGuard;

    fn on_accept(&self, stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        self.on_accept_with_peer(stop_rx, None)
    }

    fn on_accept_with_peer(
        &self,
        stop_rx: watch::Receiver<bool>,
        peer_pid: Option<u32>,
    ) -> (Self::Iface, Self::Guard) {
        let conn_permit = self.shared.quota.acquire_connection();
        let fallback_id = (1u64 << 63) | self.shared.conn_seq.fetch_add(1, Ordering::Relaxed);
        let owner_id = peer_pid.map_or(fallback_id, u64::from);
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();
        let instances = Arc::new(AsyncMutex::new(ClientInstances {
            active_decoder: None,
            active_encoder: None,
        }));
        let svc = Arc::new(CodecClientService {
            shared: Arc::clone(&self.shared),
            owner_id,
            signal_tx,
            instances: Arc::clone(&instances),
        });
        let guard = CodecClientGuard {
            _conn_permit: conn_permit,
            instances,
            signal_rx: Some(signal_rx),
            stop_rx,
            pump_task: None,
        };
        (CodecInterface::new(svc), guard)
    }

    fn on_connected(&self, guard: &mut Self::Guard, conn: Connection) {
        let Some(signal_rx) = guard.signal_rx.take() else {
            return;
        };
        let stop_rx = guard.stop_rx.clone();
        guard.pump_task = Some(tokio::spawn(run_signal_pump(conn, signal_rx, stop_rx)));
    }

    fn on_disconnected_async(
        &self,
        mut guard: Self::Guard,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async move {
            if let Some(pump) = guard.pump_task.take() {
                pump.abort();
                let _ = pump.await;
            }
            let (dec, enc) = {
                let mut insts = guard.instances.lock().await;
                (insts.active_decoder.take(), insts.active_encoder.take())
            };
            if let Some(dec) = dec {
                destroy_decoder(&dec, &self.shared).await;
            }
            if let Some(enc) = enc {
                destroy_encoder(&enc, &self.shared).await;
            }
            drop(guard._conn_permit);
        })
    }
}

async fn run_signal_pump(
    conn: Connection,
    mut rx: mpsc::UnboundedReceiver<CodecSignal>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let Ok(emitter) = SignalEmitter::new(&conn, CODEC_OBJECT_PATH) else {
        return;
    };
    loop {
        let next = tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            () = conn.closed() => break,
            next = rx.recv() => next,
        };
        let Some(sig) = next else { break };
        if let Err(err) = emit_signal(&emitter, sig).await {
            warn!("codec signal emit failed: {err}");
            break;
        }
    }
}

async fn emit_signal(emitter: &SignalEmitter<'_>, sig: CodecSignal) -> zbus::Result<()> {
    match sig {
        CodecSignal::InputDone { buf_index, status } => {
            CodecInterface::input_done(emitter, buf_index, status).await
        }
        CodecSignal::OutputReady { payload: p, fence } => {
            CodecInterface::output_ready(
                emitter,
                p.cap_index,
                p.frame_handle,
                p.fourcc,
                p.pts_us,
                p.flags,
                (p.width, p.height, p.stride_y, p.stride_uv, p.uv_offset),
                (p.crop_left, p.crop_top, p.crop_width, p.crop_height),
                (p.color.standard, p.color.transfer, p.color.range),
                (p.pool_id, p.buf_id, p.generation),
                opt_fd_to_vec(fence),
            )
            .await
        }
        CodecSignal::SourceChange(p) => {
            CodecInterface::source_change(
                emitter,
                p.width,
                p.height,
                p.crop_left,
                p.crop_top,
                p.crop_width,
                p.crop_height,
                p.fourcc,
                p.color.standard,
                p.color.transfer,
                p.color.range,
                p.min_capture_bufs,
            )
            .await
        }
        CodecSignal::Eos => CodecInterface::eos(emitter).await,
        CodecSignal::Error { error_name } => CodecInterface::error(emitter, error_name).await,
        CodecSignal::EncInputDone {
            buf_index,
            status,
            release_fence,
        } => {
            CodecInterface::enc_input_done(emitter, buf_index, status, opt_fd_to_vec(release_fence))
                .await
        }
        CodecSignal::EncOutputReady {
            cap_index,
            bytes_used,
            flags,
            pts_us,
        } => CodecInterface::enc_output_ready(emitter, cap_index, bytes_used, flags, pts_us).await,
    }
}

pub(super) fn status_to_dbus(status: i32) -> asl_dbus::Result<()> {
    if status == 0 {
        Ok(())
    } else {
        Err(ErrnoError::from_raw(status, "codec operation failed"))
    }
}
