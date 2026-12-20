//! Per-connection P2P D-Bus service adapter (`dev.asl.Camera1`) and ordered signal pump
//! delegating stream orchestration to [`crate::server::ServerShared`].

use std::future::Future;
use std::os::fd::OwnedFd;
use std::pin::Pin;
use std::sync::Arc;

use asl_dbus::{ClientHandler, Errno, errno_to_dbus, opt_fd_to_vec};
use asl_dbus_contracts::camera::{
    CAMERA_OBJECT_PATH, CameraDeviceWire, CameraInterface, CameraLeaseWire, CameraService,
};
use asl_media::ahb_pool::AhbTransport;
use log::warn;
use tokio::sync::{Mutex as AsyncMutex, mpsc, watch};
use tokio::task::JoinHandle;
use zbus::{Connection, OwnedFd as ZbusOwnedFd, object_server::SignalEmitter};

use crate::client::{CameraSignal, ClientStream};
use crate::protocol::devices_to_wire;
use crate::server::{ClientStartParams, ServerShared};

struct CameraClientService<T: AhbTransport> {
    shared: Arc<ServerShared<T>>,
    client_id: u64,
    active_stream: Arc<AsyncMutex<Option<Arc<ClientStream<T>>>>>,
    signal_tx: mpsc::UnboundedSender<CameraSignal>,
}

#[async_trait::async_trait]
impl<T: AhbTransport> CameraService for CameraClientService<T> {
    async fn list_cameras(&self) -> asl_dbus::Result<Vec<CameraDeviceWire>> {
        Ok(devices_to_wire(&self.shared.devices))
    }

    async fn attach_ahb_consumer(
        &self,
        ctrl_fd: ZbusOwnedFd,
        side_fd: ZbusOwnedFd,
    ) -> asl_dbus::Result<u64> {
        self.shared
            .attach_ahb_consumer(OwnedFd::from(ctrl_fd), OwnedFd::from(side_fd))
    }

    async fn start_stream(
        &self,
        camera_index: u32,
        mode: u32,
        pixfmt: u32,
        width: u32,
        height: u32,
        fps: u32,
        num_slots: u32,
    ) -> asl_dbus::Result<()> {
        let mut active = self.active_stream.lock().await;
        if active.is_some() {
            return Err(errno_to_dbus(Errno::EBUSY));
        }
        let params = ClientStartParams {
            camera_index,
            mode,
            pixfmt,
            width,
            height,
            fps,
            num_slots,
        };
        let stream = self
            .shared
            .start_client_stream(self.client_id, params, self.signal_tx.clone())
            .await?;
        *active = Some(stream);
        Ok(())
    }

    async fn register_slot(
        &self,
        slot_index: u32,
        size: u32,
        memfd: ZbusOwnedFd,
    ) -> asl_dbus::Result<()> {
        let stream = self.active_stream.lock().await.clone();
        let Some(stream) = stream else {
            return Err(errno_to_dbus(Errno::EINVAL));
        };
        let owned = OwnedFd::from(memfd);
        stream.register_cpu_slot(slot_index, size, &owned)
    }

    async fn queue_slot(&self, slot_index: u32) -> asl_dbus::Result<()> {
        let stream = self.active_stream.lock().await.clone();
        if let Some(stream) = stream {
            stream.queue_slot(slot_index);
        }
        Ok(())
    }

    async fn lease_slot(&self, slot_index: u32, peer_id: u64) -> asl_dbus::Result<CameraLeaseWire> {
        let stream = self.active_stream.lock().await.clone();
        let Some(stream) = stream else {
            return Err(errno_to_dbus(Errno::ENOENT));
        };
        let info = self
            .shared
            .lease_client_slot(&stream, slot_index, peer_id)?;
        Ok((
            info.pool_id,
            info.buf_id,
            info.generation,
            info.width,
            info.height,
        ))
    }

    async fn stop_stream(&self) -> asl_dbus::Result<()> {
        let stream = self.active_stream.lock().await.take();
        if let Some(stream) = stream {
            self.shared.stop_client_stream(&stream).await;
        }
        Ok(())
    }
}

pub(crate) struct CameraClientGuard<T: AhbTransport> {
    active_stream: Arc<AsyncMutex<Option<Arc<ClientStream<T>>>>>,
    signal_rx: Option<mpsc::UnboundedReceiver<CameraSignal>>,
    stop_rx: watch::Receiver<bool>,
    pump_task: Option<JoinHandle<()>>,
}

pub(crate) struct CameraClientHandler<T: AhbTransport> {
    pub(crate) shared: Arc<ServerShared<T>>,
}

impl<T: AhbTransport> ClientHandler for CameraClientHandler<T> {
    type Iface = CameraInterface;
    type Guard = CameraClientGuard<T>;

    fn on_accept(&self, stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        let (signal_tx, signal_rx) = mpsc::unbounded_channel();
        let active_stream = Arc::new(AsyncMutex::new(None));
        let svc = Arc::new(CameraClientService {
            shared: Arc::clone(&self.shared),
            client_id: self.shared.alloc_client_id(),
            active_stream: Arc::clone(&active_stream),
            signal_tx,
        });
        let guard = CameraClientGuard {
            active_stream,
            signal_rx: Some(signal_rx),
            stop_rx,
            pump_task: None,
        };
        (CameraInterface::new(svc), guard)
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
            let stream = guard.active_stream.lock().await.take();
            if let Some(stream) = stream {
                self.shared.stop_client_stream(&stream).await;
            }
        })
    }
}

async fn run_signal_pump(
    conn: Connection,
    mut rx: mpsc::UnboundedReceiver<CameraSignal>,
    mut stop_rx: watch::Receiver<bool>,
) {
    let Ok(emitter) = SignalEmitter::new(&conn, CAMERA_OBJECT_PATH) else {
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
        let res = match sig {
            CameraSignal::FrameReady {
                slot_index,
                bytes_used,
                width,
                height,
                stride_y,
                stride_uv,
                uv_offset,
                sequence,
                timestamp_ns,
                pool_id,
                buf_id,
                generation,
                fence,
            } => {
                CameraInterface::frame_ready(
                    &emitter,
                    slot_index,
                    bytes_used,
                    width,
                    height,
                    stride_y,
                    stride_uv,
                    uv_offset,
                    sequence,
                    timestamp_ns,
                    pool_id,
                    buf_id,
                    generation,
                    opt_fd_to_vec(fence),
                )
                .await
            }
            CameraSignal::Error { error_name } => {
                CameraInterface::stream_error(&emitter, error_name).await
            }
        };
        if let Err(err) = res {
            warn!("camera signal emit failed: {err}");
            break;
        }
    }
}
