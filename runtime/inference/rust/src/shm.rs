//! Per-container zero-copy `/dev/shm` region management and P2P D-Bus (`dbus.sock`) bridge.
//!
//! Host `InferenceService` listens on host-only `<dataDir>/run/inference/<hex16>/dbus.sock`
//! (`AuthMode::External`, `0o600`), serving `dev.asl.Inference1` (`Attach`) and
//! `dev.asl.ShmSink1` (`Deliver`). When a guest calls `SystemSharedMemoryRegister`, the host
//! invokes `dev.asl.Shm1.Lookup(req_id, key)` back to Sentry over the attached P2P D-Bus
//! connection; Sentry exports the container's `/dev/shm/<key>` memfd via outbound synchronous
//! `ShmSink1.Deliver(req_id, fd)`. The host then enforces `F_SEAL_SHRINK` (preventing cross-
//! container `ftruncate(0)` `SIGBUS`) and establishes a zero-copy `MAP_SHARED` mapping held
//! alive by `Arc<ShmRegion>` across all in-flight inference calls.

use std::{
    collections::HashMap,
    fs::File,
    io,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use asl_dbus::{AuthMode, ClientHandler, P2pDbusServer};
use asl_dbus_contracts::{
    Errno, ErrnoError, errno_with_msg,
    inference::{INFERENCE_OBJECT_PATH, InferenceInterface, InferenceService},
    shm::{SHM_SINK_OBJECT_PATH, ShmProxy, ShmSinkInterface, ShmSinkService},
};
use asl_foundation::sync::MutexUnpoisonExt;
use memmap2::{MmapOptions, MmapRaw};
use thiserror::Error;
use tokio::{
    runtime::Handle,
    sync::{oneshot, watch},
};

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum ShmError {
    #[error("invalid shared memory parameter: {0}")]
    InvalidArgument(String),
    #[error("shared memory region {0:?} not found")]
    NotFound(String),
    #[error("shared memory precondition failed: {0}")]
    FailedPrecondition(String),
    #[error("shared memory internal error: {0}")]
    Internal(String),
}

/// Validates a KServe v2 / POSIX `shm_open` key: strips at most one leading `'/'`, then
/// enforces a strict non-empty single path segment (no `.`, `..`, `/`, `\`, or NUL).
pub fn normalize_shm_key(raw: &str) -> Result<&str, ShmError> {
    let trimmed = raw.strip_prefix('/').unwrap_or(raw);
    if trimmed.is_empty() {
        return Err(ShmError::InvalidArgument(format!(
            "empty shared memory key {raw:?}"
        )));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(ShmError::InvalidArgument(format!(
            "shared memory key {raw:?} must not be '.' or '..'"
        )));
    }
    if trimmed.contains(['/', '\\', '\0']) {
        return Err(ShmError::InvalidArgument(format!(
            "shared memory key {raw:?} must be a single path segment"
        )));
    }
    Ok(trimmed)
}

/// Zero-copy `MAP_SHARED` view over a shrink-sealed host `memfd`.
///
/// Uses `memmap2::MmapRaw` (never constructing whole-region `&[u8]` / `&mut [u8]` references)
/// so concurrent reads/writes on disjoint spans and concurrent guest writes remain sound under
/// Rust's aliasing rules.
pub struct ShmRegion {
    pub name: String,
    pub key: String,
    clean_key: String,
    pub offset: u64,
    pub byte_size: u64,
    _file: File,
    mmap: MmapRaw,
    base_delta: usize,
}

// SAFETY: `MmapRaw` owns a fixed `MAP_SHARED` kernel mapping whose address and length never move
// or mutate after construction, and `_file` keeps the backing fd valid for the lifetime of `mmap`.
// Disjointness of writes within a request is enforced by `validate_no_shm_overlap`.
unsafe impl Send for ShmRegion {}
// SAFETY: Shared references only compute raw pointers and perform bounds-checked raw reads/writes.
unsafe impl Sync for ShmRegion {}

impl ShmRegion {
    /// Seals `fd` against shrinking (`F_SEAL_SHRINK`), verifies `offset + byte_size <= st_size`,
    /// and maps `[offset, offset + byte_size)` into host virtual memory.
    pub fn from_memfd(
        name: String,
        key: String,
        fd: OwnedFd,
        offset: u64,
        byte_size: u64,
    ) -> Result<Self, ShmError> {
        let clean_key = normalize_shm_key(&key)?.to_owned();
        if byte_size == 0 {
            return Err(ShmError::InvalidArgument(
                "shared memory byte_size must be > 0".to_owned(),
            ));
        }
        let end = offset.checked_add(byte_size).ok_or_else(|| {
            ShmError::InvalidArgument(format!(
                "offset {offset} + byte_size {byte_size} overflows u64"
            ))
        })?;

        ensure_shrink_seal(&fd)?;

        let file = File::from(fd);
        let file_len = file
            .metadata()
            .map_err(|err| ShmError::Internal(format!("fstat shm memfd: {err}")))?
            .len();
        if end > file_len {
            return Err(ShmError::InvalidArgument(format!(
                "region range [{offset}, {end}) exceeds shm backing file length {file_len}"
            )));
        }

        let page_size = rustix::param::page_size() as u64;
        let aligned_offset = offset & !(page_size - 1);
        let base_delta = usize::try_from(offset - aligned_offset).map_err(|_| {
            ShmError::InvalidArgument(format!("page delta overflows usize for offset {offset}"))
        })?;
        let map_len = usize::try_from(end - aligned_offset).map_err(|_| {
            ShmError::InvalidArgument(format!(
                "mapping length overflows usize for size {byte_size}"
            ))
        })?;

        // `ensure_shrink_seal` verified `F_SEAL_SHRINK` on Linux/Android so the guest cannot
        // truncate `file` below `file_len` (eliminating `SIGBUS`). `file` is owned by `ShmRegion`
        // for the entire lifetime of `mmap`.
        let mmap = MmapOptions::new()
            .offset(aligned_offset)
            .len(map_len)
            .map_raw(&file)
            .map_err(|err| ShmError::Internal(format!("mmap shm memfd: {err}")))?;

        Ok(Self {
            name,
            key,
            clean_key,
            offset,
            byte_size,
            _file: file,
            mmap,
            base_delta,
        })
    }

    pub fn clean_key(&self) -> &str {
        &self.clean_key
    }

    /// Returns a validated raw read pointer for `[rel_offset, rel_offset + len)`.
    pub fn ptr_at(&self, rel_offset: u64, len: usize) -> Result<*const u8, ShmError> {
        let (start, _) = self.checked_range(rel_offset, len)?;
        // SAFETY: `checked_range` verified `start <= start + len <= self.mmap.len()`.
        Ok(unsafe { self.mmap.as_ptr().add(start) })
    }

    /// Returns a validated raw writable pointer for `[rel_offset, rel_offset + len)` without
    /// constructing `&[u8]` or `&mut [u8]` references over shared memory.
    ///
    /// # Safety
    /// Callers must guarantee that no other concurrent writer or input reader in the same
    /// request overlaps `[rel_offset, rel_offset + len)` on the same backing shm object, and
    /// that `self` outlives all writes performed through the returned pointer.
    pub unsafe fn mut_ptr_at(&self, rel_offset: u64, len: usize) -> Result<*mut u8, ShmError> {
        let (start, _) = self.checked_range(rel_offset, len)?;
        // SAFETY: `checked_range` verified `start <= start + len <= self.mmap.len()`, `self.mmap`
        // is a writable `MAP_SHARED` `MmapRaw` backed by a shrink-sealed `memfd`, and
        // `as_mut_ptr()` preserves mutable provenance without aliasing references.
        Ok(unsafe { self.mmap.as_mut_ptr().add(start) })
    }

    /// Copies `[rel_offset, rel_offset + len)` out of the shared mapping into a private buffer.
    #[cfg(test)]
    pub fn read_copy(&self, rel_offset: u64, len: usize) -> Result<Vec<u8>, ShmError> {
        let ptr = self.ptr_at(rel_offset, len)?;
        let mut out = vec![0u8; len];
        if len > 0 {
            // SAFETY: `ptr` is valid for `len` bytes in the shrink-sealed `MmapRaw`, and `out`
            // is a freshly allocated disjoint buffer of `len` bytes.
            unsafe {
                std::ptr::copy_nonoverlapping(ptr, out.as_mut_ptr(), len);
            }
        }
        Ok(out)
    }

    /// Writes `src` directly into `[rel_offset, rel_offset + src.len())` of the shared mapping.
    ///
    /// # Safety
    /// Callers must guarantee that no other concurrent writer or input reader in the same
    /// request overlaps `[rel_offset, rel_offset + src.len())` on the same backing shm object.
    pub unsafe fn write_disjoint(&self, rel_offset: u64, src: &[u8]) -> Result<(), ShmError> {
        let (start, end) = self.checked_range(rel_offset, src.len())?;
        // SAFETY: `self.mmap` is a writable `MAP_SHARED` `MmapRaw` whose backing `memfd` is
        // shrink-sealed (`F_SEAL_SHRINK`). `start..end` is verified in-bounds of `self.mmap`,
        // `as_mut_ptr()` carries mutable provenance without constructing `&[u8]`/`&mut [u8]`,
        // and the caller guarantees this output range is disjoint from all other spans.
        unsafe {
            let dst = self.mmap.as_mut_ptr().add(start);
            std::ptr::copy_nonoverlapping(src.as_ptr(), dst, end - start);
        }
        Ok(())
    }

    fn checked_range(&self, rel_offset: u64, len: usize) -> Result<(usize, usize), ShmError> {
        let len_u64 = u64::try_from(len)
            .map_err(|_| ShmError::InvalidArgument("slice length overflows u64".to_owned()))?;
        let rel_end = rel_offset.checked_add(len_u64).ok_or_else(|| {
            ShmError::InvalidArgument(format!("shm offset {rel_offset} + len {len} overflows"))
        })?;
        if rel_end > self.byte_size {
            return Err(ShmError::InvalidArgument(format!(
                "shm slice [{rel_offset}, {rel_end}) exceeds region {:?} byte_size {}",
                self.name, self.byte_size
            )));
        }
        let rel_start = usize::try_from(rel_offset)
            .map_err(|_| ShmError::InvalidArgument("shm offset overflows usize".to_owned()))?;
        let start = self
            .base_delta
            .checked_add(rel_start)
            .ok_or_else(|| ShmError::InvalidArgument("shm start overflows usize".to_owned()))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| ShmError::InvalidArgument("shm end overflows usize".to_owned()))?;
        Ok((start, end))
    }
}

fn ensure_shrink_seal(fd: &OwnedFd) -> Result<(), ShmError> {
    use rustix::fs::{SealFlags, fcntl_add_seals, fcntl_get_seals};

    let seals = fcntl_get_seals(fd).map_err(|err| {
        ShmError::FailedPrecondition(format!("F_GET_SEALS on shm fd failed: {err}"))
    })?;
    if seals.contains(SealFlags::SHRINK) {
        return Ok(());
    }
    if seals.contains(SealFlags::SEAL) {
        return Err(ShmError::FailedPrecondition(
            "shm memfd has F_SEAL_SEAL without F_SEAL_SHRINK".to_owned(),
        ));
    }
    fcntl_add_seals(fd, SealFlags::SHRINK).map_err(|err| {
        ShmError::FailedPrecondition(format!("F_ADD_SEALS(F_SEAL_SHRINK) failed: {err}"))
    })
}

/// Validates that no two spans in the same `region` overlap when at least one is an output.
pub fn validate_no_shm_overlap(spans: &[(&str, u64, u64, bool)]) -> Result<(), ShmError> {
    for (i, &(reg_a, start_a, len_a, out_a)) in spans.iter().enumerate() {
        let end_a = start_a.saturating_add(len_a);
        for &(reg_b, start_b, len_b, out_b) in &spans[i + 1..] {
            if reg_a != reg_b || (!out_a && !out_b) {
                continue;
            }
            let end_b = start_b.saturating_add(len_b);
            if start_a < end_b && start_b < end_a {
                return Err(ShmError::InvalidArgument(format!(
                    "overlapping shared memory spans in region {reg_a:?}: [{start_a}, {end_a}) vs [{start_b}, {end_b})"
                )));
            }
        }
    }
    Ok(())
}

/// Abstracts looking up a container `/dev/shm/<key>` memfd (implemented by [`ContainerDbusBridge`]).
#[async_trait::async_trait]
pub trait ShmPeer: Send + Sync + 'static {
    async fn lookup_memfd(&self, key: &str) -> Result<OwnedFd, ShmError>;
}

struct PeerState {
    active_conn: Option<(u64, zbus::Connection)>,
    pending: HashMap<u64, oneshot::Sender<OwnedFd>>,
}

struct BridgeState {
    next_conn_gen: AtomicU64,
    next_req_id: AtomicU64,
    peer: Mutex<PeerState>,
}

impl BridgeState {
    fn new() -> Self {
        Self {
            next_conn_gen: AtomicU64::new(1),
            next_req_id: AtomicU64::new(1),
            peer: Mutex::new(PeerState {
                active_conn: None,
                pending: HashMap::new(),
            }),
        }
    }

    fn set_attached(&self, conn_gen: u64, conn: zbus::Connection) {
        let mut guard = self.peer.lock_unpoison();
        guard.active_conn = Some((conn_gen, conn));
    }

    fn clear_if_gen(&self, conn_gen: u64) {
        let mut guard = self.peer.lock_unpoison();
        if let Some((active_gen, _)) = guard.active_conn
            && active_gen == conn_gen
        {
            guard.active_conn = None;
            guard.pending.clear();
        }
    }

    fn deliver(&self, req_id: u64, fd: OwnedFd) -> asl_dbus_contracts::Result<()> {
        let tx = self.peer.lock_unpoison().pending.remove(&req_id);
        match tx {
            Some(sender) => {
                let _ = sender.send(fd);
                Ok(())
            }
            None => Err(errno_with_msg(
                Errno::ENOENT,
                format!("no pending shm lookup for req_id={req_id}"),
            )),
        }
    }
}

struct BridgeConnService {
    conn_gen: u64,
    state: Arc<BridgeState>,
}

#[async_trait::async_trait]
impl InferenceService for BridgeConnService {
    async fn attach(&self, conn: zbus::Connection) -> asl_dbus_contracts::Result<()> {
        self.state.set_attached(self.conn_gen, conn);
        Ok(())
    }
}

#[async_trait::async_trait]
impl ShmSinkService for BridgeConnService {
    async fn deliver(&self, req_id: u64, fd: OwnedFd) -> asl_dbus_contracts::Result<()> {
        self.state.deliver(req_id, fd)
    }
}

struct BridgeGuard {
    conn_gen: u64,
    sink: Option<ShmSinkInterface>,
}

struct BridgeHandler {
    state: Arc<BridgeState>,
}

impl ClientHandler for BridgeHandler {
    type Iface = InferenceInterface;
    type Guard = BridgeGuard;

    fn on_accept(&self, _stop_rx: watch::Receiver<bool>) -> (Self::Iface, Self::Guard) {
        let conn_gen = self.state.next_conn_gen.fetch_add(1, Ordering::Relaxed);
        let svc = Arc::new(BridgeConnService {
            conn_gen,
            state: Arc::clone(&self.state),
        });
        let iface = InferenceInterface::new(Arc::clone(&svc) as Arc<dyn InferenceService>);
        let sink = ShmSinkInterface::new(svc as Arc<dyn ShmSinkService>);
        (
            iface,
            BridgeGuard {
                conn_gen,
                sink: Some(sink),
            },
        )
    }

    fn configure_builder<'a>(
        &self,
        builder: zbus::connection::Builder<'a>,
        guard: &mut Self::Guard,
    ) -> zbus::connection::Builder<'a> {
        if let Some(sink) = guard.sink.take() {
            builder.serve_at(SHM_SINK_OBJECT_PATH, sink)
        } else {
            builder
        }
    }

    fn on_disconnected(&self, guard: Self::Guard) {
        self.state.clear_if_gen(guard.conn_gen);
    }
}

/// Per-container P2P D-Bus server (`<hex16>/dbus.sock`) implementing [`ShmPeer`].
pub struct ContainerDbusBridge {
    server: P2pDbusServer,
    state: Arc<BridgeState>,
}

impl ContainerDbusBridge {
    pub fn start(socket_path: PathBuf, rt: &Handle) -> io::Result<Self> {
        let state = Arc::new(BridgeState::new());
        let handler = Arc::new(BridgeHandler {
            state: Arc::clone(&state),
        });
        let server = P2pDbusServer::start(
            socket_path,
            AuthMode::External,
            INFERENCE_OBJECT_PATH,
            rt,
            handler,
        )?;
        Ok(Self { server, state })
    }

    pub async fn shutdown(&self) {
        self.server.shutdown().await;
    }
}

struct PendingCleanup {
    state: Arc<BridgeState>,
    req_id: u64,
}

impl Drop for PendingCleanup {
    fn drop(&mut self) {
        self.state.peer.lock_unpoison().pending.remove(&self.req_id);
    }
}

#[async_trait::async_trait]
impl ShmPeer for ContainerDbusBridge {
    async fn lookup_memfd(&self, key: &str) -> Result<OwnedFd, ShmError> {
        let conn = self
            .state
            .peer
            .lock_unpoison()
            .active_conn
            .as_ref()
            .map(|(_, c)| c.clone())
            .ok_or_else(|| {
                ShmError::FailedPrecondition(
                    "container Sentry shm D-Bus peer is not attached".to_owned(),
                )
            })?;

        let req_id = self.state.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (tx, mut rx) = oneshot::channel();
        self.state.peer.lock_unpoison().pending.insert(req_id, tx);
        let _cleanup = PendingCleanup {
            state: Arc::clone(&self.state),
            req_id,
        };

        let proxy = ShmProxy::builder(&conn)
            .build()
            .await
            .map_err(|err| ShmError::Internal(format!("build ShmProxy: {err}")))?;

        let lookup_res = tokio::time::timeout(LOOKUP_TIMEOUT, proxy.lookup(req_id, key.to_owned()))
            .await
            .map_err(|_| ShmError::Internal(format!("Shm1.Lookup({key:?}) timed out")))?;

        if let Err(err) = lookup_res {
            return Err(map_dbus_lookup_error(key, &err));
        }

        // Remove any undelivered sender before checking the channel so a peer that returns `Ok`
        // without calling `ShmSink1.Deliver` fails immediately instead of hanging forever.
        self.state.peer.lock_unpoison().pending.remove(&req_id);
        match rx.try_recv() {
            Ok(fd) => Ok(fd),
            Err(_) => Err(ShmError::Internal(format!(
                "Shm1.Lookup({key:?}) succeeded without delivering memfd"
            ))),
        }
    }
}

fn map_dbus_lookup_error(key: &str, err: &ErrnoError) -> ShmError {
    match err.errno() {
        Errno::ENOENT => ShmError::NotFound(key.to_owned()),
        Errno::EINVAL | Errno::ELOOP | Errno::EISDIR | Errno::ENAMETOOLONG => {
            ShmError::InvalidArgument(format!("shm key {key:?} rejected by Sentry: {err}"))
        }
        Errno::EPERM | Errno::EACCES => {
            ShmError::FailedPrecondition(format!("shm key {key:?} access denied: {err}"))
        }
        errno => ShmError::Internal(format!("shm lookup {key:?} failed ({errno:?}): {err}")),
    }
}
