//! Multi-container inference server lifecycle: per-container KServe v2 gRPC Unix socket
//! (`0o666`), host-only P2P D-Bus socket (`0o600`), and idle memory trimming.

use std::{
    collections::HashMap,
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use asl_foundation::sync::MutexUnpoisonExt;
use tokio::{
    net::UnixListener,
    runtime::Runtime,
    sync::{Notify, watch},
    task::JoinHandle,
};
use tokio_stream::wrappers::UnixListenerStream;

use crate::{
    backend::{BackendCapabilities, InferenceEngine},
    grpc_service::{ContainerContext, ContainerGrpcService},
    proto::inference::grpc_inference_service_server::GrpcInferenceServiceServer,
    shm::{ContainerDbusBridge, ShmPeer},
};

const MAX_GRPC_MESSAGE_BYTES: usize = 128 * 1024 * 1024;
const IDLE_PURGE_DELAY: Duration = Duration::from_secs(30);

struct ContainerBinding {
    ctx: Arc<ContainerContext>,
    grpc_socket_path: PathBuf,
    grpc_stop_tx: watch::Sender<bool>,
    grpc_task: JoinHandle<()>,
    dbus_bridge: Option<Arc<ContainerDbusBridge>>,
}

impl ContainerBinding {
    async fn shutdown(self) {
        let _ = self.grpc_stop_tx.send(true);
        let _ = self.grpc_task.await;
        let _ = fs::remove_file(&self.grpc_socket_path);
        if let Some(bridge) = self.dbus_bridge {
            bridge.shutdown().await;
        }
        self.ctx.clear_state();
    }
}

/// Manages all per-container listeners and background idle maintenance on a shared Tokio runtime.
pub struct InferenceServer {
    rt: Runtime,
    engine: Arc<dyn InferenceEngine>,
    bind_mu: Mutex<()>,
    containers: Arc<Mutex<HashMap<String, ContainerBinding>>>,
    active_requests: Arc<AtomicUsize>,
    activity_notify: Arc<Notify>,
    shutdown_tx: watch::Sender<bool>,
    idle_task: Mutex<Option<JoinHandle<()>>>,
}

impl InferenceServer {
    pub fn start(engine: Arc<dyn InferenceEngine>) -> io::Result<Self> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("asl-inference")
            .enable_all()
            .build()?;

        let containers: Arc<Mutex<HashMap<String, ContainerBinding>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let active_requests = Arc::new(AtomicUsize::new(0));
        let activity_notify = Arc::new(Notify::new());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let idle_handle = rt.spawn(idle_purge_loop(
            Arc::clone(&engine),
            Arc::clone(&containers),
            Arc::clone(&active_requests),
            Arc::clone(&activity_notify),
            shutdown_rx,
        ));

        Ok(Self {
            rt,
            engine,
            bind_mu: Mutex::new(()),
            containers,
            active_requests,
            activity_notify,
            shutdown_tx,
            idle_task: Mutex::new(Some(idle_handle)),
        })
    }

    pub fn capabilities(&self) -> BackendCapabilities {
        self.engine.capabilities()
    }

    /// True only when no containers remain bound (guards `EmployeeService` `trim()` termination).
    pub fn is_idle(&self) -> bool {
        self.containers.lock_unpoison().is_empty()
    }

    /// Binds both the container-visible KServe v2 gRPC socket (`0o666`) and the host-only
    /// P2P D-Bus socket (`0o600`) for `container_key`. Idempotent if already bound.
    pub fn bind_container(
        &self,
        container_key: String,
        grpc_socket_path: PathBuf,
        dbus_socket_path: PathBuf,
        models_dir: PathBuf,
        staging_dir: PathBuf,
    ) -> io::Result<()> {
        let _bind_guard = self.bind_mu.lock_unpoison();
        if self.containers.lock_unpoison().contains_key(&container_key) {
            return Ok(());
        }
        let bridge = Arc::new(ContainerDbusBridge::start(
            dbus_socket_path,
            self.rt.handle(),
        )?);
        let shm_peer: Arc<dyn ShmPeer> = Arc::clone(&bridge) as Arc<dyn ShmPeer>;
        self.bind_container_locked(
            container_key,
            grpc_socket_path,
            models_dir,
            staging_dir,
            shm_peer,
            Some(bridge),
        )
    }

    fn bind_container_locked(
        &self,
        container_key: String,
        grpc_socket_path: PathBuf,
        models_dir: PathBuf,
        staging_dir: PathBuf,
        shm_peer: Arc<dyn ShmPeer>,
        dbus_bridge: Option<Arc<ContainerDbusBridge>>,
    ) -> io::Result<()> {
        let listener = match bind_world_writable_uds(&grpc_socket_path) {
            Ok(listener) => listener,
            Err(err) => {
                if let Some(bridge) = dbus_bridge {
                    self.rt.block_on(bridge.shutdown());
                }
                return Err(err);
            }
        };
        let notify = Arc::clone(&self.activity_notify);
        let ctx = Arc::new(ContainerContext {
            container_key: container_key.clone(),
            models_dir,
            staging_dir,
            engine: Arc::clone(&self.engine),
            shm_peer,
            models: Mutex::new(HashMap::new()),
            shm_regions: Mutex::new(HashMap::new()),
            active_requests: Arc::clone(&self.active_requests),
            activity_notify: Arc::new(move || notify.notify_one()),
        });

        let svc = ContainerGrpcService::new(Arc::clone(&ctx));
        let grpc_server = GrpcInferenceServiceServer::new(svc)
            .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES);

        let (grpc_stop_tx, mut grpc_stop_rx) = watch::channel(false);
        let _enter = self.rt.enter();
        let tokio_listener = UnixListener::from_std(listener)?;
        let incoming = UnixListenerStream::new(tokio_listener);
        let key_for_log = container_key.clone();

        let grpc_task = self.rt.spawn(async move {
            let res = tonic::transport::Server::builder()
                .add_service(grpc_server)
                .serve_with_incoming_shutdown(incoming, async move {
                    let _ = grpc_stop_rx.changed().await;
                })
                .await;
            if let Err(err) = res {
                log::warn!("inference gRPC server for {key_for_log} exited with error: {err}");
            }
        });

        let binding = ContainerBinding {
            ctx,
            grpc_socket_path,
            grpc_stop_tx,
            grpc_task,
            dbus_bridge,
        };

        self.containers
            .lock_unpoison()
            .insert(container_key, binding);
        self.activity_notify.notify_one();
        Ok(())
    }

    /// Unbinds `container_key`, stops its gRPC + D-Bus listeners, and releases all loaded
    /// models and shm mappings (in-flight inference completes safely via `Arc`).
    pub fn unbind_container(&self, container_key: &str) {
        let _bind_guard = self.bind_mu.lock_unpoison();
        let removed = self.containers.lock_unpoison().remove(container_key);
        if let Some(binding) = removed {
            self.rt.block_on(binding.shutdown());
            self.activity_notify.notify_one();
        }
    }

    /// Reclaims idle allocator memory without dropping active container listeners.
    pub fn trim(&self) {
        if self.active_requests.load(Ordering::Acquire) == 0 {
            self.engine.trim_idle();
        }
    }

    /// Gracefully stops every bound container listener and background watcher.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        self.activity_notify.notify_one();
        let bindings: Vec<ContainerBinding> = self
            .containers
            .lock_unpoison()
            .drain()
            .map(|(_, v)| v)
            .collect();
        let idle = self.idle_task.lock_unpoison().take();
        self.rt.block_on(async move {
            for binding in bindings {
                binding.shutdown().await;
            }
            if let Some(task) = idle {
                let _ = task.await;
            }
        });
        self.engine.trim_idle();
    }
}

impl Drop for InferenceServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn bind_world_writable_uds(socket_path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    if let Some(parent) = socket_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _ = fs::remove_file(socket_path);
    let listener = std::os::unix::net::UnixListener::bind(socket_path)?;
    // Guest container processes may run as non-root UIDs; decorfs verifies MayWrite on connect.
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o666))?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

async fn idle_purge_loop(
    engine: Arc<dyn InferenceEngine>,
    containers: Arc<Mutex<HashMap<String, ContainerBinding>>>,
    active_requests: Arc<AtomicUsize>,
    activity_notify: Arc<Notify>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let mut purged_since_last_activity = false;
    while !*shutdown_rx.borrow() {
        let busy = active_requests.load(Ordering::Acquire) > 0
            || containers
                .lock_unpoison()
                .values()
                .any(|b| b.ctx.has_loaded_models());
        if busy {
            purged_since_last_activity = false;
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => break,
                () = activity_notify.notified() => {}
            }
            continue;
        }
        if purged_since_last_activity {
            tokio::select! {
                biased;
                _ = shutdown_rx.changed() => break,
                () = activity_notify.notified() => {}
            }
            continue;
        }
        tokio::select! {
            biased;
            _ = shutdown_rx.changed() => break,
            () = activity_notify.notified() => {}
            () = tokio::time::sleep(IDLE_PURGE_DELAY) => {
                let still_idle = active_requests.load(Ordering::Acquire) == 0
                    && !containers
                        .lock_unpoison()
                        .values()
                        .any(|b| b.ctx.has_loaded_models());
                if still_idle {
                    engine.trim_idle();
                    purged_since_last_activity = true;
                }
            }
        }
    }
}
