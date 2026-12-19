//! Single-threaded `AF_UNIX` `SOCK_SEQPACKET` server driving `libtpms` for one container.
//!
//! Ordinary TPM 2.0 commands fit inside a single 4 KiB seqpacket frame; hot checkpoint snapshots
//! and restores pass sealed blobs via `memfd` (`SCM_RIGHTS`) so arbitrary NVRAM/session sizes
//! never hit socket buffer limits.

use crate::snapshot::{
    MAX_SNAPSHOT_BYTES, build_shutdown_clear_command, build_startup_clear_command, decode_snapshot,
    encode_snapshot, response_code,
};
use asl_abi_tpm::{
    TPM_CMD_CANCEL, TPM_CMD_RESTORE, TPM_CMD_SNAPSHOT, TPM_CMD_TRANSMIT, TPM_FRAME_HEADER_SIZE,
    TPM_MAX_PAYLOAD_SIZE, TPM_MAX_WIRE_SIZE, TPM_RESP_ERR, TPM_RESP_OK, TpmReqHeader,
    TpmRespHeader,
};
use asl_libtpms::{NvramStore, TpmInstance};
use rustix::{
    event::{EventfdFlags, PollFd, PollFlags, eventfd, poll},
    fd::{AsFd, BorrowedFd, OwnedFd},
    fs::{MemfdFlags, Mode, SeekFrom, chmod, memfd_create, seek},
    io::{Errno, read, write},
    net::{
        AddressFamily, RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
        SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketFlags, SocketType, accept_with,
        bind, listen, recvmsg, sendmsg, socket_with,
    },
};
use std::{
    fs,
    io::{IoSlice, IoSliceMut},
    mem::MaybeUninit,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};
use zerocopy::{FromBytes, IntoBytes};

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
    #[error("{op} failed for {path}: {source}")]
    SocketIo {
        op: &'static str,
        path: String,
        #[source]
        source: Errno,
    },
    #[error("invalid Unix socket path {path}: {source}")]
    InvalidAddress {
        path: String,
        #[source]
        source: Errno,
    },
    #[error("failed to create wakeup eventfd: {0}")]
    Eventfd(#[source] Errno),
    #[error("failed to spawn asl-tpm worker thread: {0}")]
    Spawn(#[source] std::io::Error),
}

/// Running host TPM 2.0 session listening on `<dataDir>/run/tpm/<hex16>/tpm`.
pub struct TpmServer {
    socket_path: PathBuf,
    wake_fd: OwnedFd,
    closed: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl TpmServer {
    /// Binds the `SOCK_SEQPACKET` listener and starts the dedicated `asl-tpm` worker thread.
    /// `libtpms` is initialized lazily on the first `TPM_CMD_TRANSMIT`/`TPM_CMD_SNAPSHOT`
    /// or directly from snapshot state on `TPM_CMD_RESTORE`.
    pub fn open(
        socket_path: impl Into<PathBuf>,
        backend: Arc<dyn StateBackend>,
    ) -> Result<Self, SessionError> {
        let socket_path = socket_path.into();
        let path_str = socket_path.display().to_string();
        if let Some(parent) = socket_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::remove_file(&socket_path);

        let listener = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
            None,
        )
        .map_err(|source| SessionError::SocketIo {
            op: "socket(AF_UNIX, SOCK_SEQPACKET)",
            path: path_str.clone(),
            source,
        })?;
        let addr =
            SocketAddrUnix::new(&socket_path).map_err(|source| SessionError::InvalidAddress {
                path: path_str.clone(),
                source,
            })?;
        bind(&listener, &addr).map_err(|source| SessionError::SocketIo {
            op: "bind",
            path: path_str.clone(),
            source,
        })?;
        let _ = chmod(&socket_path, Mode::RUSR | Mode::WUSR);
        listen(&listener, 4).map_err(|source| SessionError::SocketIo {
            op: "listen",
            path: path_str,
            source,
        })?;

        let wake_fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
            .map_err(SessionError::Eventfd)?;
        let worker_wake = wake_fd
            .try_clone()
            .map_err(|err| SessionError::Spawn(std::io::Error::other(err)))?;
        let worker_path = socket_path.clone();

        let handle = thread::Builder::new()
            .name("asl-tpm".into())
            .spawn(move || {
                run_worker(&listener, &worker_wake, backend, &worker_path);
            })
            .map_err(SessionError::Spawn)?;

        Ok(Self {
            socket_path,
            wake_fd,
            closed: AtomicBool::new(false),
            worker: Mutex::new(Some(handle)),
        })
    }

    /// Signals the worker thread to flush TPM state (`TPM2_Shutdown(CLEAR)`) and terminate.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        TpmInstance::cancel_current_command();
        let _ = write(&self.wake_fd, &1u64.to_ne_bytes());
        let handle = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(join) = handle {
            let _ = join.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl Drop for TpmServer {
    fn drop(&mut self) {
        self.close();
    }
}

struct WorkerState {
    backend: Arc<dyn StateBackend>,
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

    fn shutdown(mut self) {
        if let Some(mut instance) = self.tpm.take() {
            let cmd = build_shutdown_clear_command();
            if let Err(err) = instance.execute(&cmd) {
                log::warn!("TPM2_Shutdown(CLEAR) on close failed: {err}");
            }
            drop(instance);
        }
    }

    fn handle_transmit(&mut self, seq: u32, payload: &[u8]) -> (TpmRespHeader, Vec<u8>) {
        if payload.len() < TPM_FRAME_HEADER_SIZE || payload.len() > TPM_MAX_PAYLOAD_SIZE {
            return err_reply(seq, -Errno::INVAL.raw_os_error());
        }
        let tpm = match self.ensure_started() {
            Ok(instance) => instance,
            Err(err) => {
                log::error!("vtpm start error: {err}");
                return err_reply(seq, -Errno::IO.raw_os_error());
            }
        };
        match tpm.execute(payload) {
            Ok(resp) if resp.len() <= TPM_MAX_PAYLOAD_SIZE => (
                TpmRespHeader {
                    opcode: TPM_RESP_OK,
                    seq,
                    status: 0,
                    payload_len: resp.len() as u32,
                },
                resp,
            ),
            Ok(resp) => {
                log::error!(
                    "TPM response exceeded max buffer ({} > {TPM_MAX_PAYLOAD_SIZE})",
                    resp.len()
                );
                err_reply(seq, -Errno::MSGSIZE.raw_os_error())
            }
            Err(err) => {
                log::error!("libtpms execute error: {err}");
                err_reply(seq, -Errno::IO.raw_os_error())
            }
        }
    }

    fn handle_snapshot(&mut self, seq: u32) -> (TpmRespHeader, Option<OwnedFd>) {
        let tpm = match self.ensure_started() {
            Ok(instance) => instance,
            Err(err) => {
                log::error!("vtpm snapshot start error: {err}");
                return (err_header(seq, -Errno::IO.raw_os_error()), None);
            }
        };
        let snapshot = match tpm.snapshot_state() {
            Ok(snap) => snap,
            Err(err) => {
                log::error!("libtpms snapshot_state error: {err}");
                return (err_header(seq, -Errno::IO.raw_os_error()), None);
            }
        };
        let encoded = match encode_snapshot(&snapshot) {
            Ok(bytes) => bytes,
            Err(err) => {
                log::error!("snapshot encode error: {err}");
                return (err_header(seq, -Errno::IO.raw_os_error()), None);
            }
        };
        let sealed = match self.backend.seal_checkpoint(&encoded) {
            Ok(bytes) if bytes.len() <= MAX_SNAPSHOT_BYTES => bytes,
            Ok(bytes) => {
                log::error!("sealed snapshot too large ({} bytes)", bytes.len());
                return (err_header(seq, -Errno::FBIG.raw_os_error()), None);
            }
            Err(err) => {
                log::error!("seal_checkpoint error: {err}");
                return (err_header(seq, -Errno::IO.raw_os_error()), None);
            }
        };
        match write_memfd(&sealed) {
            Ok(fd) => (
                TpmRespHeader {
                    opcode: TPM_RESP_OK,
                    seq,
                    status: 0,
                    payload_len: sealed.len() as u32,
                },
                Some(fd),
            ),
            Err(err) => {
                log::error!("creating snapshot memfd failed: {err}");
                (err_header(seq, -Errno::IO.raw_os_error()), None)
            }
        }
    }

    fn handle_restore(&mut self, seq: u32, payload_len: u32, fd: Option<OwnedFd>) -> TpmRespHeader {
        let Some(memfd) = fd else {
            log::error!("TPM_CMD_RESTORE missing snapshot memfd");
            return err_header(seq, -Errno::INVAL.raw_os_error());
        };
        let expected_len = payload_len as usize;
        if expected_len == 0 || expected_len > MAX_SNAPSHOT_BYTES {
            log::error!("TPM_CMD_RESTORE invalid snapshot size {expected_len}");
            return err_header(seq, -Errno::INVAL.raw_os_error());
        }
        let sealed = match read_exact_fd(memfd.as_fd(), expected_len) {
            Ok(bytes) => bytes,
            Err(err) => {
                log::error!("TPM_CMD_RESTORE read memfd failed: {err}");
                return err_header(seq, -Errno::IO.raw_os_error());
            }
        };
        // Verify and decrypt BEFORE touching active libtpms state or target NVRAM files.
        let plaintext = match self.backend.unseal_checkpoint(&sealed) {
            Ok(bytes) => bytes,
            Err(err) => {
                log::error!("TPM_CMD_RESTORE unseal_checkpoint failed: {err}");
                return err_header(seq, -Errno::ACCESS.raw_os_error());
            }
        };
        let snapshot = match decode_snapshot(&plaintext) {
            Ok(snap) => snap,
            Err(err) => {
                log::error!("TPM_CMD_RESTORE decode_snapshot failed: {err}");
                return err_header(seq, -Errno::INVAL.raw_os_error());
            }
        };

        // Drop any currently active instance before loading restored state into libtpms globals.
        self.tpm = None;
        let adapter: Arc<dyn NvramStore> = Arc::new(BackendNvramAdapter(self.backend.clone()));
        let restored = match TpmInstance::start_from_snapshot(adapter, &snapshot) {
            Ok(instance) => instance,
            Err(err) => {
                log::error!("TPM_CMD_RESTORE start_from_snapshot failed: {err}");
                return err_header(seq, -Errno::IO.raw_os_error());
            }
        };
        if let Err(err) = self.backend.store("permall", &snapshot.permanent) {
            log::error!("TPM_CMD_RESTORE persisting target permall failed: {err}");
            drop(restored);
            return err_header(seq, -Errno::IO.raw_os_error());
        }
        self.tpm = Some(restored);
        TpmRespHeader {
            opcode: TPM_RESP_OK,
            seq,
            status: 0,
            payload_len: 0,
        }
    }
}

fn err_header(seq: u32, status: i32) -> TpmRespHeader {
    TpmRespHeader {
        opcode: TPM_RESP_ERR,
        seq,
        status,
        payload_len: 0,
    }
}

fn err_reply(seq: u32, status: i32) -> (TpmRespHeader, Vec<u8>) {
    (err_header(seq, status), Vec::new())
}

fn run_worker(
    listener: &OwnedFd,
    wake_fd: &OwnedFd,
    backend: Arc<dyn StateBackend>,
    socket_path: &Path,
) {
    let mut state = WorkerState { backend, tpm: None };
    let mut clients: Vec<OwnedFd> = Vec::new();
    let mut recv_buf = vec![0u8; TPM_MAX_WIRE_SIZE];

    loop {
        let mut pfds = Vec::with_capacity(2 + clients.len());
        pfds.push(PollFd::new(wake_fd, PollFlags::IN));
        pfds.push(PollFd::new(listener, PollFlags::IN));
        for client in &clients {
            pfds.push(PollFd::new(client, PollFlags::IN));
        }

        match poll(&mut pfds, None) {
            Ok(_) => {}
            Err(Errno::INTR) => continue,
            Err(err) => {
                log::error!("asl-tpm poll failed for {}: {err}", socket_path.display());
                break;
            }
        }

        let wake_ready = pfds[0].revents().contains(PollFlags::IN);
        let listener_ready = pfds[1].revents().contains(PollFlags::IN);
        let client_revents: Vec<PollFlags> = pfds[2..].iter().map(PollFd::revents).collect();
        drop(pfds);

        if wake_ready {
            break;
        }

        if listener_ready {
            accept_clients(listener, &mut clients);
        }

        let mut remove_indices = Vec::new();
        for (idx, revents) in client_revents.into_iter().enumerate() {
            if revents.is_empty() {
                continue;
            }
            if revents.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR)
                && !serve_client(clients[idx].as_fd(), &mut state, &mut recv_buf)
            {
                remove_indices.push(idx);
            }
        }
        for idx in remove_indices.into_iter().rev() {
            clients.swap_remove(idx);
        }
    }

    drop(clients);
    state.shutdown();
}

fn accept_clients(listener: &OwnedFd, clients: &mut Vec<OwnedFd>) {
    loop {
        match accept_with(listener, SocketFlags::CLOEXEC | SocketFlags::NONBLOCK) {
            Ok(client) => clients.push(client),
            Err(Errno::AGAIN | Errno::INTR) => break,
            Err(err) => {
                log::warn!("asl-tpm accept failed: {err}");
                break;
            }
        }
    }
}

/// Processes one `SOCK_SEQPACKET` request; returns `false` when the client disconnected.
fn serve_client(fd: BorrowedFd<'_>, state: &mut WorkerState, recv_buf: &mut [u8]) -> bool {
    let mut cmsg_space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut iov = [IoSliceMut::new(recv_buf)];
    let mut anc = RecvAncillaryBuffer::new(&mut cmsg_space);
    let msg = match recvmsg(
        fd,
        &mut iov,
        &mut anc,
        RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
    ) {
        Ok(msg) => msg,
        Err(Errno::AGAIN | Errno::INTR) => return true,
        Err(_) => return false,
    };
    if msg.bytes == 0 {
        return false;
    }

    let mut fds: Vec<OwnedFd> = anc
        .drain()
        .filter_map(|cmsg| match cmsg {
            RecvAncillaryMessage::ScmRights(iter) => Some(iter),
            _ => None,
        })
        .flatten()
        .collect();

    let packet = &recv_buf[..msg.bytes];
    let hdr_size = size_of::<TpmReqHeader>();
    let Ok(req) = TpmReqHeader::read_from_prefix(packet).map(|(h, _)| h) else {
        let _ = send_reply(fd, &err_header(0, -Errno::INVAL.raw_os_error()), &[], None);
        return true;
    };
    let payload = &packet[hdr_size..];

    match req.opcode {
        TPM_CMD_TRANSMIT => {
            if payload.len() != req.payload_len as usize {
                send_reply(
                    fd,
                    &err_header(req.seq, -Errno::INVAL.raw_os_error()),
                    &[],
                    None,
                )
            } else {
                let (resp_hdr, resp_body) = state.handle_transmit(req.seq, payload);
                send_reply(fd, &resp_hdr, &resp_body, None)
            }
        }
        TPM_CMD_CANCEL => {
            TpmInstance::cancel_current_command();
            let hdr = TpmRespHeader {
                opcode: TPM_RESP_OK,
                seq: req.seq,
                status: 0,
                payload_len: 0,
            };
            send_reply(fd, &hdr, &[], None)
        }
        TPM_CMD_SNAPSHOT => {
            let (resp_hdr, memfd) = state.handle_snapshot(req.seq);
            send_reply(fd, &resp_hdr, &[], memfd.as_ref().map(AsFd::as_fd))
        }
        TPM_CMD_RESTORE => {
            let memfd = if fds.is_empty() {
                None
            } else {
                Some(fds.remove(0))
            };
            let resp_hdr = state.handle_restore(req.seq, req.payload_len, memfd);
            send_reply(fd, &resp_hdr, &[], None)
        }
        _ => send_reply(
            fd,
            &err_header(req.seq, -Errno::NOSYS.raw_os_error()),
            &[],
            None,
        ),
    }
}

fn send_reply(
    fd: BorrowedFd<'_>,
    header: &TpmRespHeader,
    payload: &[u8],
    attach_fd: Option<BorrowedFd<'_>>,
) -> bool {
    let iov = [IoSlice::new(header.as_bytes()), IoSlice::new(payload)];
    let mut cmsg_space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut anc = SendAncillaryBuffer::new(&mut cmsg_space);
    let fds_arr;
    if let Some(attached) = attach_fd {
        fds_arr = [attached];
        let _ = anc.push(SendAncillaryMessage::ScmRights(&fds_arr));
    }
    loop {
        match sendmsg(fd, &iov, &mut anc, SendFlags::NOSIGNAL) {
            Ok(_) => return true,
            Err(Errno::INTR) => {}
            Err(_) => return false,
        }
    }
}

fn write_memfd(bytes: &[u8]) -> Result<OwnedFd, Errno> {
    let fd = memfd_create("asl-tpm-snapshot", MemfdFlags::CLOEXEC)?;
    let mut offset = 0;
    while offset < bytes.len() {
        match write(&fd, &bytes[offset..]) {
            Ok(0) => return Err(Errno::IO),
            Ok(n) => offset += n,
            Err(Errno::INTR) => {}
            Err(err) => return Err(err),
        }
    }
    seek(&fd, SeekFrom::Start(0))?;
    Ok(fd)
}

fn read_exact_fd(fd: BorrowedFd<'_>, len: usize) -> Result<Vec<u8>, Errno> {
    seek(fd, SeekFrom::Start(0))?;
    let mut out = vec![0u8; len];
    let mut offset = 0;
    while offset < len {
        match read(fd, &mut out[offset..]) {
            Ok(0) => return Err(Errno::INVAL),
            Ok(n) => offset += n,
            Err(Errno::INTR) => {}
            Err(err) => return Err(err),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::net::connect;
    use std::collections::HashMap;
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
    }

    impl StateBackend for TestBackend {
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
            Ok(plaintext.iter().map(|b| b ^ self.seal_key).collect())
        }

        fn unseal_checkpoint(&self, ciphertext: &[u8]) -> Result<Vec<u8>, String> {
            Ok(ciphertext.iter().map(|b| b ^ self.seal_key).collect())
        }
    }

    fn connect_client(path: &Path) -> OwnedFd {
        let fd = socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .expect("client socket");
        let addr = SocketAddrUnix::new(path).expect("unix addr");
        connect(&fd, &addr).expect("connect");
        fd
    }

    fn rpc(
        fd: BorrowedFd<'_>,
        opcode: u32,
        seq: u32,
        payload: &[u8],
        send_fd: Option<BorrowedFd<'_>>,
    ) -> (TpmRespHeader, Vec<u8>, Vec<OwnedFd>) {
        let req = TpmReqHeader {
            opcode,
            seq,
            payload_len: payload.len() as u32,
            flags: 0,
        };
        let iov = [IoSlice::new(req.as_bytes()), IoSlice::new(payload)];
        let mut cmsg_space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut anc = SendAncillaryBuffer::new(&mut cmsg_space);
        let fds_arr;
        if let Some(attached) = send_fd {
            fds_arr = [attached];
            let _ = anc.push(SendAncillaryMessage::ScmRights(&fds_arr));
        }
        sendmsg(fd, &iov, &mut anc, SendFlags::NOSIGNAL).expect("sendmsg");

        let mut buf = vec![0u8; TPM_MAX_WIRE_SIZE];
        let mut r_cmsg = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
        let mut riov = [IoSliceMut::new(&mut buf)];
        let mut ranc = RecvAncillaryBuffer::new(&mut r_cmsg);
        let rmsg = recvmsg(fd, &mut riov, &mut ranc, RecvFlags::CMSG_CLOEXEC).expect("recvmsg");
        let rfds: Vec<OwnedFd> = ranc
            .drain()
            .filter_map(|cmsg| match cmsg {
                RecvAncillaryMessage::ScmRights(iter) => Some(iter),
                _ => None,
            })
            .flatten()
            .collect();
        let (hdr, rest) = TpmRespHeader::read_from_prefix(&buf[..rmsg.bytes]).expect("resp hdr");
        (hdr, rest.to_vec(), rfds)
    }

    fn rpc_restore(
        fd: BorrowedFd<'_>,
        seq: u32,
        sealed_len: u32,
        memfd: BorrowedFd<'_>,
    ) -> TpmRespHeader {
        let req = TpmReqHeader {
            opcode: TPM_CMD_RESTORE,
            seq,
            payload_len: sealed_len,
            flags: 0,
        };
        let iov = [IoSlice::new(req.as_bytes())];
        let mut cmsg_space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut anc = SendAncillaryBuffer::new(&mut cmsg_space);
        let fds_arr = [memfd];
        let _ = anc.push(SendAncillaryMessage::ScmRights(&fds_arr));
        sendmsg(fd, &iov, &mut anc, SendFlags::NOSIGNAL).expect("sendmsg restore");

        let mut buf = vec![0u8; size_of::<TpmRespHeader>()];
        let mut r_cmsg = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut riov = [IoSliceMut::new(&mut buf)];
        let mut ranc = RecvAncillaryBuffer::new(&mut r_cmsg);
        let rmsg = recvmsg(fd, &mut riov, &mut ranc, RecvFlags::CMSG_CLOEXEC).expect("recvmsg");
        TpmRespHeader::read_from_bytes(&buf[..rmsg.bytes]).expect("restore resp")
    }

    #[test]
    fn transmit_snapshot_leave_running_and_restore_over_seqpacket() {
        let dir = std::env::temp_dir().join(format!("asl-tpm-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let sock_a = dir.join("tpm-a.sock");
        let sock_b = dir.join("tpm-b.sock");

        let backend_a = Arc::new(TestBackend {
            blobs: Mutex::new(HashMap::new()),
            seal_key: 0x5A,
        });
        let server_a = TpmServer::open(&sock_a, backend_a).expect("open A");
        let client_a = connect_client(&sock_a);

        // Send TPM2_GetRandom(16) without explicit startup (auto-started by worker).
        let mut cmd_buf = [0u8; 32];
        let mut writer = TpmWriter::new(&mut cmd_buf);
        tpm_marshal_command(
            &TpmGetRandomCommand {
                handles: [],
                bytes_requested: TpmUint16::from(16u16),
            },
            TpmSt::NoSessions,
            &[],
            &mut writer,
        )
        .unwrap();
        let cmd_len = writer.len();
        let get_random = &cmd_buf[..cmd_len];

        let (hdr, body, _) = rpc(client_a.as_fd(), TPM_CMD_TRANSMIT, 1, get_random, None);
        assert_eq!(hdr.opcode, TPM_RESP_OK);
        assert_eq!(hdr.seq, 1);
        assert_eq!(response_code(&body), Some(0));
        assert_eq!(body.len(), 10 + 2 + 16);

        // Capture encrypted snapshot via memfd (non-destructive).
        let (snap_hdr, _, snap_fds) = rpc(client_a.as_fd(), TPM_CMD_SNAPSHOT, 2, &[], None);
        assert_eq!(snap_hdr.opcode, TPM_RESP_OK);
        assert_eq!(snap_fds.len(), 1);
        let sealed_bytes =
            read_exact_fd(snap_fds[0].as_fd(), snap_hdr.payload_len as usize).expect("read memfd");

        // Original server keeps serving (--leave-running).
        let (hdr2, body2, _) = rpc(client_a.as_fd(), TPM_CMD_TRANSMIT, 3, get_random, None);
        assert_eq!(hdr2.opcode, TPM_RESP_OK);
        assert_eq!(response_code(&body2), Some(0));

        drop(client_a);
        server_a.close();

        // Restore into server B with an empty backing store.
        let backend_b = Arc::new(TestBackend {
            blobs: Mutex::new(HashMap::new()),
            seal_key: 0x5A,
        });
        let server_b = TpmServer::open(&sock_b, backend_b.clone()).expect("open B");
        let client_b = connect_client(&sock_b);

        let restore_fd = write_memfd(&sealed_bytes).expect("write restore memfd");
        let rest_hdr = rpc_restore(
            client_b.as_fd(),
            10,
            sealed_bytes.len() as u32,
            restore_fd.as_fd(),
        );
        assert_eq!(rest_hdr.opcode, TPM_RESP_OK);
        assert!(
            backend_b.blobs.lock().unwrap().contains_key("permall"),
            "restore must persist permanent state to target backend"
        );

        let (hdr3, body3, _) = rpc(client_b.as_fd(), TPM_CMD_TRANSMIT, 11, get_random, None);
        assert_eq!(hdr3.opcode, TPM_RESP_OK);
        assert_eq!(response_code(&body3), Some(0));

        drop(client_b);
        server_b.close();
        let _ = fs::remove_dir_all(&dir);
    }
}
