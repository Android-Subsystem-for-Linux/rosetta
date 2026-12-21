//! P2P D-Bus server (`dev.asl.Tpm1`) driving `libtpms` for one container.
//!
//! `asl-tpm` runs a lightweight `current_thread` Tokio runtime dedicated to non-blocking P2P
//! D-Bus I/O, while blocking `libtpms` cryptographic operations and `AndroidKeyStore` persistence
//! run serially on a single dedicated OS thread (`asl-tpm-exec`) to preserve `libtpms`'s
//! process-global single-thread affinity without stalling D-Bus accept, handshakes, or shutdown.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
};

use asl_dbus::{AuthMode, ClientHandler, Errno, P2pDbusServer, errno_with_msg};
use asl_dbus_contracts::tpm::{
    TPM_FRAME_HEADER_SIZE, TPM_MAX_PAYLOAD_SIZE, TPM_OBJECT_PATH, TpmInterface, TpmService,
};
use asl_libtpms::{NvramStore, TpmInstance};
use tokio::sync::{mpsc as async_mpsc, oneshot, watch};

use crate::snapshot::{
    MAX_SNAPSHOT_BYTES, build_shutdown_clear_command, build_startup_clear_command, decode_snapshot,
    encode_snapshot, response_code,
};

const COMMAND_QUEUE_CAPACITY: usize = 32;

/// Host persistence and checkpoint sealing callbacks implemented by Kotlin (`AndroidKeyStore`)
/// on Android and by an in-memory/file backend in host unit tests.
pub trait StateBackend: Send + Sync + 'static {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, String>;
    fn store(&self, name: &str, data: &[u8]) -> Result<(), String>;
    fn delete(&self, name: &str, must_exist: bool) -> Result<(), String>;
    fn seal_checkpoint(&self, plaintext: &[u8]) -> Result<Vec<u8>, String>;
    fn unseal_checkpoint(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String>;
}

struct BackendNvramAdapter(Arc<dyn StateBackend>);

impl NvramStore for BackendNvramAdapter {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
        self.0.load(name)
    }

    fn store(&self, name: &str, data: &[u8]) -> Result<(), String> {
        self.0.store(name, data)
    }

    fn delete(&self, name: &str, must_exist: bool) -> Result<(), String> {
        self.0.delete(name, must_exist)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("failed to bind P2P D-Bus socket {path}: {source}")]
    SocketIo {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to build asl-tpm Tokio runtime: {0}")]
    Runtime(#[source] std::io::Error),
    #[error("failed to spawn asl-tpm worker thread: {0}")]
    Spawn(#[source] std::io::Error),
}

/// Running host TPM 2.0 P2P D-Bus session listening on `<dataDir>/run/tpm/<hex16>/tpm`.
pub struct TpmServer {
    stop_tx: watch::Sender<bool>,
    closed: Arc<AtomicBool>,
    in_flight_cmd: Arc<AtomicBool>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl TpmServer {
    /// Binds the P2P D-Bus listener on `asl-tpm` and starts the dedicated single-threaded
    /// `asl-tpm-exec` worker for `libtpms`. `libtpms` is initialized lazily on the first
    /// `Transmit`/`Snapshot` or directly from snapshot state on `Restore`.
    pub fn open(
        socket_path: impl Into<PathBuf>,
        backend: Arc<dyn StateBackend>,
    ) -> Result<Self, SessionError> {
        let socket_path = socket_path.into();
        let (stop_tx, stop_rx) = watch::channel(false);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), SessionError>>(1);
        let closed = Arc::new(AtomicBool::new(false));
        let worker_closed = Arc::clone(&closed);
        let in_flight_cmd = Arc::new(AtomicBool::new(false));
        let worker_in_flight = Arc::clone(&in_flight_cmd);

        let handle = thread::Builder::new()
            .name("asl-tpm".into())
            .spawn(move || {
                run_worker(
                    socket_path,
                    backend,
                    worker_in_flight,
                    worker_closed,
                    stop_rx,
                    ready_tx,
                );
            })
            .map_err(SessionError::Spawn)?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop_tx,
                closed,
                in_flight_cmd,
                worker: Mutex::new(Some(handle)),
            }),
            Ok(Err(err)) => {
                let _ = handle.join();
                Err(err)
            }
            Err(_) => {
                let _ = handle.join();
                Err(SessionError::Spawn(std::io::Error::other(
                    "asl-tpm worker exited before signalling readiness",
                )))
            }
        }
    }

    /// Signals the I/O and executor threads to flush TPM state (`TPM2_Shutdown(CLEAR)`) and
    /// terminate.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.stop_tx.send(true);
        if self.in_flight_cmd.load(Ordering::SeqCst) {
            TpmInstance::cancel_current_command();
        }
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(join) = handle {
            let _ = join.join();
        }
    }
}

impl Drop for TpmServer {
    fn drop(&mut self) {
        self.close();
    }
}

struct WorkerState {
    backend: Arc<dyn StateBackend>,
    in_flight_cmd: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    tpm: Option<TpmInstance>,
}

impl WorkerState {
    fn ensure_started(&mut self) -> Result<&mut TpmInstance, String> {
        if self.tpm.is_none() {
            let adapter: Arc<dyn NvramStore> = Arc::new(BackendNvramAdapter(self.backend.clone()));
            let mut instance =
                TpmInstance::start(adapter).map_err(|e| format!("libtpms start failed: {e}"))?;
            let startup_cmd = build_startup_clear_command();
            let resp = instance
                .execute(&startup_cmd)
                .map_err(|e| format!("TPM2_Startup(CLEAR) execute failed: {e}"))?;
            let rc = response_code(&resp)
                .ok_or_else(|| format!("short TPM2_Startup response ({} bytes)", resp.len()))?;
            if rc != 0 {
                return Err(format!("TPM2_Startup(CLEAR) returned TPM_RC 0x{rc:08x}"));
            }
            self.tpm = Some(instance);
        }
        Ok(self.tpm.as_mut().expect("tpm initialized above"))
    }

    fn shutdown_tpm(&mut self) {
        if let Some(mut instance) = self.tpm.take() {
            let cmd = build_shutdown_clear_command();
            if let Err(err) = instance.execute(&cmd) {
                log::warn!("TPM2_Shutdown(CLEAR) on close failed: {err}");
            }
            drop(instance);
        }
    }

    fn transmit(&mut self, payload: &[u8]) -> asl_dbus::Result<Vec<u8>> {
        let in_flight_flag = Arc::clone(&self.in_flight_cmd);
        let closed = Arc::clone(&self.closed);
        let tpm = self.ensure_started().map_err(|err| {
            log::error!("vtpm start error: {err}");
            errno_with_msg(Errno::EIO, err)
        })?;
        struct InFlightGuard(Arc<AtomicBool>);
        impl Drop for InFlightGuard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        in_flight_flag.store(true, Ordering::SeqCst);
        let _guard = InFlightGuard(in_flight_flag);
        if closed.load(Ordering::SeqCst) {
            return Err(errno_with_msg(Errno::ECANCELED, "TPM server shutting down"));
        }
        match tpm.execute(payload) {
            Ok(resp) if resp.len() <= TPM_MAX_PAYLOAD_SIZE => Ok(resp),
            Ok(resp) => {
                let msg = format!(
                    "TPM response exceeded max buffer ({} > {TPM_MAX_PAYLOAD_SIZE})",
                    resp.len()
                );
                log::error!("{msg}");
                Err(errno_with_msg(Errno::EMSGSIZE, msg))
            }
            Err(err) => {
                let msg = format!("libtpms execute error: {err}");
                log::error!("{msg}");
                Err(errno_with_msg(Errno::EIO, msg))
            }
        }
    }

    fn snapshot(&mut self) -> asl_dbus::Result<Vec<u8>> {
        let tpm = self.ensure_started().map_err(|err| {
            log::error!("vtpm snapshot start error: {err}");
            errno_with_msg(Errno::EIO, err)
        })?;
        let snapshot = tpm.snapshot_state().map_err(|err| {
            let msg = format!("libtpms snapshot_state error: {err}");
            log::error!("{msg}");
            errno_with_msg(Errno::EIO, msg)
        })?;
        let encoded = encode_snapshot(&snapshot).map_err(|err| {
            let msg = format!("snapshot encode error: {err}");
            log::error!("{msg}");
            errno_with_msg(Errno::EIO, msg)
        })?;
        match self.backend.seal_checkpoint(&encoded) {
            Ok(bytes) if bytes.len() <= MAX_SNAPSHOT_BYTES => Ok(bytes),
            Ok(bytes) => {
                let msg = format!("sealed snapshot too large ({} bytes)", bytes.len());
                log::error!("{msg}");
                Err(errno_with_msg(Errno::EFBIG, msg))
            }
            Err(err) => {
                let msg = format!("seal_checkpoint error: {err}");
                log::error!("{msg}");
                Err(errno_with_msg(Errno::EIO, msg))
            }
        }
    }

    fn restore(&mut self, sealed: &[u8]) -> asl_dbus::Result<()> {
        // Verify and decrypt BEFORE touching active libtpms state or target NVRAM files.
        let plaintext = self.backend.unseal_checkpoint(sealed).map_err(|err| {
            let msg = format!("unseal_checkpoint failed: {err}");
            log::error!("TPM restore: {msg}");
            errno_with_msg(Errno::EACCES, msg)
        })?;
        let snapshot = decode_snapshot(&plaintext).map_err(|err| {
            let msg = format!("decode_snapshot failed: {err}");
            log::error!("TPM restore: {msg}");
            errno_with_msg(Errno::EINVAL, msg)
        })?;

        // Capture rollback snapshot before dropping active TPM instance so failed restores
        // (corrupt libtpms blobs or target NVRAM write error) leave the running TPM intact.
        let rollback = match self.tpm.as_mut() {
            Some(active) => match active.snapshot_state() {
                Ok(snap) => Some(snap),
                Err(err) => {
                    let msg = format!("capturing rollback snapshot failed: {err}");
                    log::error!("TPM restore: {msg}");
                    return Err(errno_with_msg(Errno::EIO, msg));
                }
            },
            None => None,
        };

        // Drop any currently active instance before loading restored state into libtpms globals.
        self.tpm = None;
        let adapter: Arc<dyn NvramStore> = Arc::new(BackendNvramAdapter(self.backend.clone()));
        let restored = match TpmInstance::start_from_snapshot(Arc::clone(&adapter), &snapshot) {
            Ok(instance) => instance,
            Err(err) => {
                self.rollback_tpm(adapter, rollback);
                let msg = format!("start_from_snapshot failed: {err}");
                log::error!("TPM restore: {msg}");
                return Err(errno_with_msg(Errno::EIO, msg));
            }
        };
        if let Err(err) = self.backend.store("permall", &snapshot.permanent) {
            drop(restored);
            self.rollback_tpm(adapter, rollback);
            let msg = format!("persisting target permall failed: {err}");
            log::error!("TPM restore: {msg}");
            return Err(errno_with_msg(Errno::EIO, msg));
        }
        self.tpm = Some(restored);
        Ok(())
    }

    fn rollback_tpm(
        &mut self,
        adapter: Arc<dyn NvramStore>,
        rollback: Option<asl_libtpms::TpmSnapshot>,
    ) {
        if let Some(prev) = rollback {
            match TpmInstance::start_from_snapshot(adapter, &prev) {
                Ok(restored) => {
                    self.tpm = Some(restored);
                }
                Err(err) => {
                    log::error!("TPM restore rollback failed: {err}");
                }
            }
        }
    }
}

enum TpmRequest {
    Transmit {
        payload: Vec<u8>,
        reply: oneshot::Sender<asl_dbus::Result<Vec<u8>>>,
    },
    Snapshot {
        reply: oneshot::Sender<asl_dbus::Result<Vec<u8>>>,
    },
    Restore {
        sealed: Vec<u8>,
        reply: oneshot::Sender<asl_dbus::Result<()>>,
    },
}

struct TpmDbusService {
    cmd_tx: async_mpsc::Sender<TpmRequest>,
}

impl TpmDbusService {
    async fn dispatch<T>(
        &self,
        build: impl FnOnce(oneshot::Sender<asl_dbus::Result<T>>) -> TpmRequest,
    ) -> asl_dbus::Result<T> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(build(reply_tx))
            .await
            .map_err(|_| errno_with_msg(Errno::ENODEV, "TPM executor shut down"))?;
        reply_rx
            .await
            .map_err(|_| errno_with_msg(Errno::ECANCELED, "TPM executor closed before reply"))?
    }
}

#[async_trait::async_trait]
impl TpmService for TpmDbusService {
    async fn transmit(&self, cmd: Vec<u8>) -> asl_dbus::Result<Vec<u8>> {
        if cmd.len() < TPM_FRAME_HEADER_SIZE || cmd.len() > TPM_MAX_PAYLOAD_SIZE {
            return Err(errno_with_msg(
                Errno::EINVAL,
                format!("invalid TPM frame length {}", cmd.len()),
            ));
        }
        self.dispatch(|reply| TpmRequest::Transmit {
            payload: cmd,
            reply,
        })
        .await
    }

    async fn snapshot(&self) -> asl_dbus::Result<Vec<u8>> {
        self.dispatch(|reply| TpmRequest::Snapshot { reply }).await
    }

    async fn restore(&self, blob: Vec<u8>) -> asl_dbus::Result<()> {
        if blob.is_empty() || blob.len() > MAX_SNAPSHOT_BYTES {
            let msg = format!("invalid TPM snapshot size {}", blob.len());
            log::error!("TPM restore: {msg}");
            return Err(errno_with_msg(Errno::EINVAL, msg));
        }
        self.dispatch(|reply| TpmRequest::Restore {
            sealed: blob,
            reply,
        })
        .await
    }
}

struct TpmClientHandler {
    service: Arc<TpmDbusService>,
}

impl ClientHandler for TpmClientHandler {
    type Iface = TpmInterface;
    type Guard = ();

    fn on_accept(&self, _stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        (
            TpmInterface::new(Arc::clone(&self.service) as Arc<dyn TpmService>),
            (),
        )
    }
}

fn run_tpm_executor(
    backend: Arc<dyn StateBackend>,
    in_flight_cmd: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    mut cmd_rx: async_mpsc::Receiver<TpmRequest>,
) {
    let mut state = WorkerState {
        backend,
        in_flight_cmd,
        closed,
        tpm: None,
    };
    while let Some(request) = cmd_rx.blocking_recv() {
        if state.closed.load(Ordering::Acquire) {
            break;
        }
        match request {
            TpmRequest::Transmit { payload, reply } => {
                let _ = reply.send(state.transmit(&payload));
            }
            TpmRequest::Snapshot { reply } => {
                let _ = reply.send(state.snapshot());
            }
            TpmRequest::Restore { sealed, reply } => {
                let _ = reply.send(state.restore(&sealed));
            }
        }
    }
    state.shutdown_tpm();
}

fn run_worker(
    socket_path: PathBuf,
    backend: Arc<dyn StateBackend>,
    in_flight_cmd: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    mut stop_rx: watch::Receiver<bool>,
    ready_tx: mpsc::SyncSender<Result<(), SessionError>>,
) {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            let _ = ready_tx.send(Err(SessionError::Runtime(err)));
            return;
        }
    };

    let (cmd_tx, cmd_rx) = async_mpsc::channel(COMMAND_QUEUE_CAPACITY);
    let exec_handle = match thread::Builder::new()
        .name("asl-tpm-exec".into())
        .spawn(move || {
            run_tpm_executor(backend, in_flight_cmd, closed, cmd_rx);
        }) {
        Ok(handle) => handle,
        Err(err) => {
            let _ = ready_tx.send(Err(SessionError::Spawn(err)));
            return;
        }
    };

    let handler = Arc::new(TpmClientHandler {
        service: Arc::new(TpmDbusService { cmd_tx }),
    });

    rt.block_on(async move {
        let path_str = socket_path.display().to_string();
        let server = match P2pDbusServer::start(
            socket_path,
            AuthMode::External,
            TPM_OBJECT_PATH,
            &tokio::runtime::Handle::current(),
            handler,
        ) {
            Ok(server) => server,
            Err(source) => {
                let _ = ready_tx.send(Err(SessionError::SocketIo {
                    path: path_str,
                    source,
                }));
                return;
            }
        };
        let _ = ready_tx.send(Ok(()));
        if !*stop_rx.borrow() {
            let _ = stop_rx.changed().await;
        }
        server.shutdown().await;
    });

    // Drop the runtime before joining `asl-tpm-exec` so all zbus tasks release `cmd_tx`.
    drop(rt);
    let _ = exec_handle.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use asl_dbus_contracts::tpm::TpmProxy;
    use std::{collections::HashMap, fs, os::unix::net::UnixStream, path::Path};
    use tpm2_protocol::{
        TpmWriter,
        basic::TpmUint16,
        data::TpmSt,
        frame::{TpmGetRandomCommand, tpm_marshal_command},
    };

    #[derive(Default)]
    struct TestBackend {
        blobs: Mutex<HashMap<String, Vec<u8>>>,
        seal_key: u8,
        fail_store: AtomicBool,
    }

    impl StateBackend for TestBackend {
        fn load(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self.blobs.lock().unwrap().get(name).cloned())
        }

        fn store(&self, name: &str, data: &[u8]) -> Result<(), String> {
            if self.fail_store.load(Ordering::Acquire) {
                return Err("injected store failure".to_owned());
            }
            self.blobs
                .lock()
                .unwrap()
                .insert(name.to_owned(), data.to_vec());
            Ok(())
        }

        fn delete(&self, name: &str, must_exist: bool) -> Result<(), String> {
            let removed = self.blobs.lock().unwrap().remove(name).is_some();
            if must_exist && !removed {
                return Err(format!("missing {name}"));
            }
            Ok(())
        }

        fn seal_checkpoint(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
            Ok(plaintext.iter().map(|b| b ^ self.seal_key).collect())
        }

        fn unseal_checkpoint(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
            Ok(ciphertext.iter().map(|b| b ^ self.seal_key).collect())
        }
    }

    async fn connect_proxy(path: &Path) -> TpmProxy<'static> {
        let stream = UnixStream::connect(path).expect("connect unix");
        let conn = zbus::connection::Builder::unix_stream(stream)
            .p2p()
            .build()
            .await
            .expect("p2p dbus handshake");
        TpmProxy::new(&conn).await.expect("tpm proxy")
    }

    fn build_get_random(bytes: u16) -> Vec<u8> {
        let mut cmd_buf = [0u8; 32];
        let mut writer = TpmWriter::new(&mut cmd_buf);
        tpm_marshal_command(
            &TpmGetRandomCommand {
                handles: [],
                bytes_requested: TpmUint16::from(bytes),
            },
            TpmSt::NoSessions,
            &[],
            &mut writer,
        )
        .unwrap();
        let len = writer.len();
        cmd_buf[..len].to_vec()
    }

    #[tokio::test(flavor = "current_thread")]
    async fn transmit_snapshot_leave_running_and_restore_over_p2p_dbus() {
        let dir = std::env::temp_dir().join(format!("asl-tpm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock_a = dir.join("tpm-a.sock");
        let sock_b = dir.join("tpm-b.sock");

        let backend_a = Arc::new(TestBackend {
            blobs: Mutex::new(HashMap::new()),
            seal_key: 0x5A,
            fail_store: AtomicBool::new(false),
        });
        let server_a = TpmServer::open(&sock_a, backend_a).expect("open A");
        let proxy_a = connect_proxy(&sock_a).await;

        let get_random = build_get_random(16);
        let body = proxy_a
            .transmit(get_random.clone())
            .await
            .expect("transmit A");
        assert_eq!(response_code(&body), Some(0));
        assert_eq!(body.len(), 10 + 2 + 16);

        // Capture encrypted snapshot directly over D-Bus (non-destructive).
        let sealed_bytes = proxy_a.snapshot().await.expect("snapshot A");
        assert!(!sealed_bytes.is_empty());

        // Original server keeps serving (--leave-running).
        let body2 = proxy_a
            .transmit(get_random.clone())
            .await
            .expect("leave-running transmit");
        assert_eq!(response_code(&body2), Some(0));

        drop(proxy_a);
        server_a.close();

        // Restore into server B with an empty backing store.
        let backend_b = Arc::new(TestBackend {
            blobs: Mutex::new(HashMap::new()),
            seal_key: 0x5A,
            fail_store: AtomicBool::new(false),
        });
        let server_b = TpmServer::open(&sock_b, backend_b.clone()).expect("open B");
        let proxy_b = connect_proxy(&sock_b).await;

        proxy_b.restore(sealed_bytes).await.expect("restore into B");
        assert!(
            backend_b.blobs.lock().unwrap().contains_key("permall"),
            "restore must persist permanent state to target backend"
        );

        let body3 = proxy_b.transmit(get_random).await.expect("transmit B");
        assert_eq!(response_code(&body3), Some(0));

        drop(proxy_b);
        server_b.close();
        let _ = fs::remove_dir_all(&dir);
    }

    const CMD_PCR_READ_16: [u8; 20] = [
        0x80, 0x01, // TPM_ST_NO_SESSIONS
        0x00, 0x00, 0x00, 0x14, // size = 20
        0x00, 0x00, 0x01, 0x7e, // TPM_CC_PCR_Read
        0x00, 0x00, 0x00, 0x01, // count = 1
        0x00, 0x0b, // TPM_ALG_SHA256
        0x03, // sizeofSelect = 3
        0x00, 0x00, 0x01, // PCR 16
    ];

    fn cmd_pcr_extend_16(digest: [u8; 32]) -> Vec<u8> {
        let mut out = Vec::with_capacity(65);
        out.extend_from_slice(&0x8002u16.to_be_bytes());
        out.extend_from_slice(&65u32.to_be_bytes());
        out.extend_from_slice(&0x0000_0182u32.to_be_bytes());
        out.extend_from_slice(&16u32.to_be_bytes());
        out.extend_from_slice(&9u32.to_be_bytes());
        out.extend_from_slice(&0x4000_0009u32.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.push(0);
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&1u32.to_be_bytes());
        out.extend_from_slice(&0x000bu16.to_be_bytes());
        out.extend_from_slice(&digest);
        out
    }

    #[tokio::test(flavor = "current_thread")]
    async fn failed_hot_restore_preserves_running_tpm_state() {
        let dir = std::env::temp_dir().join(format!("asl-tpm-atomic-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("tpm.sock");

        let backend = Arc::new(TestBackend {
            blobs: Mutex::new(HashMap::new()),
            seal_key: 0x33,
            fail_store: AtomicBool::new(false),
        });
        let server = TpmServer::open(&sock, backend.clone()).expect("open");
        let proxy = connect_proxy(&sock).await;

        let ext = cmd_pcr_extend_16([0x77; 32]);
        assert_eq!(response_code(&proxy.transmit(ext).await.unwrap()), Some(0));
        let pcr_before = proxy.transmit(CMD_PCR_READ_16.to_vec()).await.unwrap();
        assert_eq!(response_code(&pcr_before), Some(0));

        // 1. Corrupt snapshot blobs that pass unseal + envelope decode but fail libtpms SetState.
        let bad_snap = asl_libtpms::TpmSnapshot {
            permanent: vec![0xDE, 0xAD, 0xBE, 0xEF],
            volatile: vec![0x01, 0x02],
            save_state: Vec::new(),
        };
        let encoded_bad = encode_snapshot(&bad_snap).unwrap();
        let sealed_bad = backend.seal_checkpoint(&encoded_bad).unwrap();
        assert!(proxy.restore(sealed_bad).await.is_err());

        // Active TPM must have been rolled back intact with the exact same PCR 16 value.
        let pcr_after_bad = proxy.transmit(CMD_PCR_READ_16.to_vec()).await.unwrap();
        assert_eq!(pcr_after_bad, pcr_before);

        // 2. Valid snapshot where persisting target `permall` fails must also roll back.
        let valid_sealed = proxy.snapshot().await.expect("valid snapshot");
        backend.fail_store.store(true, Ordering::Release);
        assert!(proxy.restore(valid_sealed).await.is_err());
        backend.fail_store.store(false, Ordering::Release);

        let pcr_after_store_err = proxy.transmit(CMD_PCR_READ_16.to_vec()).await.unwrap();
        assert_eq!(pcr_after_store_err, pcr_before);

        drop(proxy);
        server.close();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn closing_idle_uninitialized_server_is_safe() {
        let dir = std::env::temp_dir().join(format!("asl-tpm-idle-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("tpm.sock");
        let backend = Arc::new(TestBackend::default());
        let server = TpmServer::open(&sock, backend).expect("open idle server");
        server.close();
        let _ = fs::remove_dir_all(&dir);
    }

    struct BlockingSealBackend {
        blobs: Mutex<HashMap<String, Vec<u8>>>,
        entered: (Mutex<bool>, std::sync::Condvar),
        release: (Mutex<bool>, std::sync::Condvar),
    }

    impl BlockingSealBackend {
        fn new() -> Self {
            Self {
                blobs: Mutex::new(HashMap::new()),
                entered: (Mutex::new(false), std::sync::Condvar::new()),
                release: (Mutex::new(false), std::sync::Condvar::new()),
            }
        }

        fn wait_entered(&self) {
            let (lock, cvar) = &self.entered;
            let mut flag = lock.lock().unwrap();
            while !*flag {
                flag = cvar.wait(flag).unwrap();
            }
        }

        fn release_seal(&self) {
            let (lock, cvar) = &self.release;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
    }

    impl StateBackend for BlockingSealBackend {
        fn load(&self, name: &str) -> Result<Option<Vec<u8>>, String> {
            Ok(self.blobs.lock().unwrap().get(name).cloned())
        }

        fn store(&self, name: &str, data: &[u8]) -> Result<(), String> {
            self.blobs
                .lock()
                .unwrap()
                .insert(name.to_owned(), data.to_vec());
            Ok(())
        }

        fn delete(&self, name: &str, must_exist: bool) -> Result<(), String> {
            let removed = self.blobs.lock().unwrap().remove(name).is_some();
            if must_exist && !removed {
                return Err(format!("missing {name}"));
            }
            Ok(())
        }

        fn seal_checkpoint(&self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
            {
                let (lock, cvar) = &self.entered;
                *lock.lock().unwrap() = true;
                cvar.notify_all();
            }
            {
                let (lock, cvar) = &self.release;
                let mut done = lock.lock().unwrap();
                while !*done {
                    done = cvar.wait(done).unwrap();
                }
            }
            Ok(plaintext.to_vec())
        }

        fn unseal_checkpoint(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
            Ok(ciphertext.to_vec())
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn blocking_tpm_operation_does_not_stall_dbus_accept_and_serializes_requests() {
        let dir = std::env::temp_dir().join(format!("asl-tpm-nonblock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("tpm.sock");

        let backend = Arc::new(BlockingSealBackend::new());
        let server = TpmServer::open(&sock, backend.clone()).expect("open");
        let proxy_a = connect_proxy(&sock).await;

        let get_random = build_get_random(16);
        assert_eq!(
            response_code(&proxy_a.transmit(get_random.clone()).await.unwrap()),
            Some(0)
        );

        let snap_task = tokio::spawn(async move {
            let res = proxy_a.snapshot().await;
            (proxy_a, res)
        });

        let wait_backend = Arc::clone(&backend);
        tokio::task::spawn_blocking(move || wait_backend.wait_entered())
            .await
            .unwrap();

        // While `asl-tpm-exec` is blocked in `seal_checkpoint`, `asl-tpm` must still accept new
        // D-Bus connections and reject malformed frames without waiting on the executor thread.
        let proxy_b = tokio::time::timeout(std::time::Duration::from_secs(2), connect_proxy(&sock))
            .await
            .expect("P2P D-Bus handshake must not stall while TPM executor is busy");
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                proxy_b.transmit(vec![0x80, 0x01]),
            )
            .await
            .expect("fast-fail validation must not wait on blocked executor")
            .is_err()
        );

        let queued_tx = tokio::spawn(async move {
            let res = proxy_b.transmit(get_random).await;
            (proxy_b, res)
        });

        backend.release_seal();

        let (proxy_a, snap_res) = snap_task.await.unwrap();
        assert!(!snap_res.expect("snapshot completes").is_empty());
        let (proxy_b, tx_res) = queued_tx.await.unwrap();
        assert_eq!(response_code(&tx_res.expect("queued transmit")), Some(0));

        drop(proxy_a);
        drop(proxy_b);
        server.close();
        let _ = fs::remove_dir_all(&dir);
    }
}
