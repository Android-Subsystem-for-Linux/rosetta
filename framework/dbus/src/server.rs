//! Generic AF_UNIX peer-to-peer D-Bus server with `JoinSet` lifecycle management
//! and cooperative graceful shutdown.

use std::{
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use asl_foundation::sync::MutexUnpoisonExt;
use tokio::{
    net::{UnixListener, UnixStream},
    runtime::Handle,
    sync::watch,
    task::{JoinHandle, JoinSet},
};
use zbus::{Connection, Guid, connection::AuthMechanism, object_server::Interface};

/// SASL authentication mode and corresponding Unix socket permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuthMode {
    /// Same-UID peers verified via kernel credentials (`0600` socket permissions).
    External,
    /// Cross-UID container peers isolated by bind mount (`0666` socket permissions).
    Anonymous,
}

impl AuthMode {
    fn mechanism(self) -> AuthMechanism {
        match self {
            Self::External => AuthMechanism::External,
            Self::Anonymous => AuthMechanism::Anonymous,
        }
    }

    fn socket_mode(self) -> u32 {
        match self {
            Self::External => 0o600,
            Self::Anonymous => 0o666,
        }
    }
}

/// Per-connection lifecycle hooks implemented by each P2P D-Bus host service.
pub trait ClientHandler: Send + Sync + 'static {
    type Iface: Interface;
    type Guard: Send + 'static;

    /// Constructs the per-connection D-Bus interface and opaque session guard before handshake.
    fn on_accept(&self, stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard);

    /// Peer-credential-aware variant of [`Self::on_accept`]; defaults to [`Self::on_accept`].
    fn on_accept_with_peer(
        &self,
        stop_rx: watch::Receiver<bool>,
        _peer_pid: Option<u32>,
    ) -> (Self::Iface, Self::Guard) {
        self.on_accept(stop_rx)
    }

    /// Allows registering additional interfaces on the P2P connection builder before the
    /// handshake completes so every interface is immediately reachable once connected.
    fn configure_builder<'a>(
        &self,
        builder: zbus::connection::Builder<'a>,
        _guard: &mut Self::Guard,
    ) -> zbus::connection::Builder<'a> {
        builder
    }

    /// Invoked once the P2P D-Bus handshake completes.
    fn on_connected(&self, _guard: &mut Self::Guard, _conn: Connection) {}

    /// Invoked after the connection closes (or server stops) and `conn` has been dropped.
    fn on_disconnected(&self, _guard: Self::Guard) {}

    /// Async disconnect hook invoked after `conn` is dropped; defaults to calling
    /// [`Self::on_disconnected`]. Override when teardown must await async host calls.
    fn on_disconnected_async(
        &self,
        guard: Self::Guard,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        self.on_disconnected(guard);
        Box::pin(std::future::ready(()))
    }
}

/// Manages a listening AF_UNIX P2P D-Bus socket and all active client connections.
pub struct P2pDbusServer {
    socket_path: PathBuf,
    stop_tx: watch::Sender<bool>,
    accept_task: Mutex<Option<JoinHandle<()>>>,
    cleaned_up: AtomicBool,
}

impl P2pDbusServer {
    /// Binds `socket_path`, cleans any stale socket inode, and spawns the accept loop on `rt`.
    pub fn start<H: ClientHandler>(
        socket_path: PathBuf,
        auth_mode: AuthMode,
        object_path: &'static str,
        rt: &Handle,
        handler: Arc<H>,
    ) -> io::Result<Self> {
        if let Some(parent) = socket_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(&socket_path);
        let std_listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
        fs::set_permissions(
            &socket_path,
            fs::Permissions::from_mode(auth_mode.socket_mode()),
        )?;
        let expected_uid = fs::metadata(&socket_path)?.uid();
        std_listener.set_nonblocking(true)?;

        let _enter = rt.enter();
        let listener = UnixListener::from_std(std_listener)?;
        let (stop_tx, stop_rx) = watch::channel(false);
        let handle = rt.spawn(accept_loop(
            listener,
            auth_mode,
            expected_uid,
            object_path,
            stop_rx,
            handler,
        ));

        Ok(Self {
            socket_path,
            stop_tx,
            accept_task: Mutex::new(Some(handle)),
            cleaned_up: AtomicBool::new(false),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Signals all connections to stop, awaits their disconnect handlers, and unlinks the socket.
    pub async fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
        let task = self.accept_task.lock_unpoison().take();
        if let Some(handle) = task {
            // Abort the accept loop if the caller cancels `shutdown()` (e.g. via timeout)
            // so `accept_loop` cannot remain detached holding `Arc<H>`.
            struct AbortOnDrop(Option<JoinHandle<()>>);
            impl Drop for AbortOnDrop {
                fn drop(&mut self) {
                    if let Some(h) = self.0.take() {
                        h.abort();
                    }
                }
            }
            let mut guard = AbortOnDrop(Some(handle));
            if let Some(h) = guard.0.as_mut() {
                let _ = h.await;
            }
            guard.0 = None;
        }
        self.remove_socket_once();
    }

    fn remove_socket_once(&self) {
        if !self.cleaned_up.swap(true, Ordering::AcqRel) {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

impl Drop for P2pDbusServer {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
        if let Some(handle) = self.accept_task.lock_unpoison().take() {
            handle.abort();
        }
        self.remove_socket_once();
    }
}

pub(crate) fn is_transient_accept_error(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    ) || err.raw_os_error().is_some_and(|code| {
        matches!(
            asl_dbus_contracts::Errno::new(code),
            asl_dbus_contracts::Errno::ENOMEM
                | asl_dbus_contracts::Errno::ENFILE
                | asl_dbus_contracts::Errno::EMFILE
                | asl_dbus_contracts::Errno::ENOBUFS
        )
    })
}

async fn accept_loop<H: ClientHandler>(
    listener: UnixListener,
    auth_mode: AuthMode,
    expected_uid: u32,
    object_path: &'static str,
    mut stop_rx: watch::Receiver<bool>,
    handler: Arc<H>,
) {
    let mut conns = JoinSet::new();
    while !*stop_rx.borrow() {
        tokio::select! {
            biased;
            _ = stop_rx.changed() => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let h = Arc::clone(&handler);
                    let stop = stop_rx.clone();
                    conns.spawn(serve_client(
                        stream,
                        auth_mode,
                        expected_uid,
                        object_path,
                        stop,
                        h,
                    ));
                }
                Err(err) if is_transient_accept_error(&err) => {
                    log::warn!("asl_dbus: transient accept error on {object_path}: {err}");
                    tokio::select! {
                        biased;
                        _ = stop_rx.changed() => break,
                        () = tokio::time::sleep(Duration::from_millis(50)) => {}
                    }
                }
                Err(err) => {
                    log::warn!("asl_dbus: accept on {object_path} failed: {err}");
                    break;
                }
            },
        }
    }
    while conns.join_next().await.is_some() {}
}

async fn serve_client<H: ClientHandler>(
    stream: UnixStream,
    auth_mode: AuthMode,
    expected_uid: u32,
    object_path: &'static str,
    mut stop_rx: watch::Receiver<bool>,
    handler: Arc<H>,
) {
    let cred = match stream.peer_cred() {
        Ok(c) => Some(c),
        Err(err) if auth_mode == AuthMode::External => {
            log::warn!("asl_dbus: peer_cred on {object_path} failed: {err}");
            return;
        }
        Err(_) => None,
    };
    if auth_mode == AuthMode::External
        && let Some(ref c) = cred
        && c.uid() != expected_uid
    {
        log::warn!(
            "asl_dbus: rejecting peer uid {} on {object_path} (expected {expected_uid})",
            c.uid()
        );
        return;
    }
    let peer_pid = cred
        .and_then(|c| c.pid())
        .and_then(|pid| u32::try_from(pid).ok());
    let Ok(std_stream) = stream.into_std() else {
        return;
    };
    let (iface, mut guard) = handler.on_accept_with_peer(stop_rx.clone(), peer_pid);
    let builder = zbus::connection::Builder::unix_stream(std_stream)
        .server(Guid::generate())
        .p2p()
        .auth_mechanism(auth_mode.mechanism())
        .serve_at(object_path, iface);
    let builder = handler.configure_builder(builder, &mut guard);

    let conn = tokio::select! {
        biased;
        _ = stop_rx.changed() => {
            handler.on_disconnected_async(guard).await;
            return;
        }
        res = builder.build() => match res {
            Ok(c) => c,
            Err(err) => {
                log::warn!("asl_dbus: P2P handshake on {object_path} failed: {err}");
                handler.on_disconnected_async(guard).await;
                return;
            }
        },
    };

    handler.on_connected(&mut guard, conn.clone());
    tokio::select! {
        biased;
        _ = stop_rx.changed() => {}
        () = conn.closed() => {}
    }
    drop(conn);
    handler.on_disconnected_async(guard).await;
}
