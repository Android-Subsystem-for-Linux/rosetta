//! Multi-peer persistent AHB pool sender with per-peer dedicated blocking workers, once-only
//! side-channel handle registration, explicit `Unregister` broadcasts, and multi-consumer
//! refcounted fence merging.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rustix::io::fcntl_dupfd_cloexec;
use rustix::net::sockopt::Timeout;

use crate::seqpacket::{recv_seqpacket_with_fds, send_seqpacket_timeout};
use crate::sync_fence::merge_fences_or_wait;
use asl_foundation::sync::lock_unpoison;

use super::wire::{
    AHB_SIDE_MAGIC, AhbCtrlMsg, AhbReplyMsg, AhbSideHeader, MAX_CTRL_MSG_LEN, make_wakeup_pipe,
    poll_readable_or_wakeup, set_socket_timeout, shutdown_fd, write_all_timeout,
};
use super::{AhbFrameMeta, AhbTransport, DEFAULT_SIDE_IO_TIMEOUT, alloc_pool_id};

const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

type OnReleasedFn = Arc<dyn Fn(u64, u64, u64, Option<OwnedFd>) + Send + Sync>;
type LeaseKey = (u64, u64, u64); // (pool_id, buf_id, generation)

/// Parameters for leasing a buffer frame via [`AhbPoolSender::lease_to_peer`] or
/// [`AhbPoolSender::lease_to_peers`].
#[derive(Debug)]
pub struct AhbLeaseRequest<H> {
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub handle: H,
    pub meta: AhbFrameMeta,
    pub acquire_fence: Option<OwnedFd>,
}

enum PeerTxCmd<H> {
    Lease {
        need_register: bool,
        reg_seq: u64,
        req: AhbLeaseRequest<H>,
    },
    Unregister {
        pool_id: u64,
        buf_id: u64,
        reg_seq: u64,
    },
}

type LeaseTarget<H> = (u64, bool, u64, mpsc::Sender<PeerTxCmd<H>>);
type PreparedLeaseBatch<H> = (Vec<LeaseTarget<H>>, Vec<Option<OwnedFd>>);
type UnregisterTarget<H> = (u64, u64, mpsc::Sender<PeerTxCmd<H>>);

struct PeerRecord<H> {
    tx: mpsc::Sender<PeerTxCmd<H>>,
    ctrl_fd: Arc<OwnedFd>,
    side_fd: Arc<OwnedFd>,
    _wake_w: OwnedFd,
    registered: HashMap<(u64, u64), u64>,
    next_reg_seq: u64,
}

struct ActiveLease {
    holders: HashSet<u64>,
    fences: Vec<OwnedFd>,
}

struct SenderState<H> {
    peers: HashMap<u64, PeerRecord<H>>,
    leases: HashMap<LeaseKey, ActiveLease>,
}

struct SenderShared<T: AhbTransport> {
    transport: Arc<T>,
    side_timeout: Duration,
    on_released: OnReleasedFn,
    state: Mutex<SenderState<T::Handle>>,
}

/// Multi-peer producer endpoint for the persistent cross-process AHB pool protocol.
pub struct AhbPoolSender<T: AhbTransport> {
    next_peer_id: AtomicU64,
    shared: Arc<SenderShared<T>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl<T: AhbTransport> AhbPoolSender<T> {
    /// Creates a new sender using [`DEFAULT_SIDE_IO_TIMEOUT`].
    ///
    /// `on_released(pool_id, buf_id, generation, release_fence)` fires once every peer holding
    /// `(pool_id, buf_id, generation)` has released it (or disconnected), with all returned
    /// release fences merged via `SYNC_IOC_MERGE`.
    pub fn new(
        transport: Arc<T>,
        on_released: impl Fn(u64, u64, u64, Option<OwnedFd>) + Send + Sync + 'static,
    ) -> Self {
        Self::with_side_timeout(transport, DEFAULT_SIDE_IO_TIMEOUT, on_released)
    }

    /// Creates a new sender with an explicit side-channel / control I/O timeout.
    pub fn with_side_timeout(
        transport: Arc<T>,
        side_timeout: Duration,
        on_released: impl Fn(u64, u64, u64, Option<OwnedFd>) + Send + Sync + 'static,
    ) -> Self {
        Self {
            next_peer_id: AtomicU64::new(1),
            shared: Arc::new(SenderShared {
                transport,
                side_timeout,
                on_released: Arc::new(on_released),
                state: Mutex::new(SenderState {
                    peers: HashMap::new(),
                    leases: HashMap::new(),
                }),
            }),
            threads: Mutex::new(Vec::new()),
        }
    }

    /// Allocates a process-wide monotonically increasing `pool_id` starting at `1`.
    pub fn alloc_pool_id() -> u64 {
        alloc_pool_id()
    }

    /// Attaches a consumer peer (`ctrl_fd` `SOCK_SEQPACKET`, `side_fd` `SOCK_STREAM`) driven by
    /// dedicated blocking worker threads. Returns the assigned `peer_id`.
    pub fn add_peer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> io::Result<u64> {
        self.reap_finished_threads();
        let peer_id = self.next_peer_id.fetch_add(1, Ordering::Relaxed);
        let (wake_r, wake_w) = make_wakeup_pipe()?;
        let (tx, rx) = mpsc::channel::<PeerTxCmd<T::Handle>>();
        let ctrl = Arc::new(ctrl_fd);
        let side = Arc::new(side_fd);

        {
            let mut guard = lock_unpoison(&self.shared.state);
            guard.peers.insert(
                peer_id,
                PeerRecord {
                    tx,
                    ctrl_fd: Arc::clone(&ctrl),
                    side_fd: Arc::clone(&side),
                    _wake_w: wake_w,
                    registered: HashMap::new(),
                    next_reg_seq: 1,
                },
            );
        }

        let shared_tx = Arc::clone(&self.shared);
        let ctrl_tx = Arc::clone(&ctrl);
        let side_tx = Arc::clone(&side);
        let tx_handle = thread::Builder::new()
            .name(format!("asl-ahb-tx-{peer_id}"))
            .spawn(move || {
                run_peer_tx_worker(&shared_tx, peer_id, ctrl_tx.as_fd(), side_tx.as_fd(), &rx);
            })
            .inspect_err(|_| {
                teardown_peer(&self.shared, peer_id);
            })?;

        let shared_rx = Arc::clone(&self.shared);
        let rx_handle = match thread::Builder::new()
            .name(format!("asl-ahb-rx-{peer_id}"))
            .spawn(move || run_peer_rx_worker(&shared_rx, peer_id, ctrl.as_fd(), wake_r.as_fd()))
        {
            Ok(handle) => handle,
            Err(err) => {
                teardown_peer(&self.shared, peer_id);
                let _ = tx_handle.join();
                return Err(err);
            }
        };

        let mut threads = lock_unpoison(&self.threads);
        threads.push(tx_handle);
        threads.push(rx_handle);
        Ok(peer_id)
    }

    /// Leases a frame to a single consumer peer `peer_id`.
    pub fn lease_to_peer(&self, peer_id: u64, req: AhbLeaseRequest<T::Handle>) -> io::Result<()> {
        let dispatched = self.lease_to_peers(&[peer_id], req)?;
        if dispatched == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                format!("AHB peer {peer_id} is not connected"),
            ));
        }
        Ok(())
    }

    /// Leases a frame to one or more consumer peers under a shared multi-consumer refcount.
    /// Returns the number of live peers accepted (or `NotConnected` if none of `peer_ids` are live).
    pub fn lease_to_peers(
        &self,
        peer_ids: &[u64],
        req: AhbLeaseRequest<T::Handle>,
    ) -> io::Result<usize> {
        let AhbLeaseRequest {
            pool_id,
            buf_id,
            generation,
            handle,
            meta,
            acquire_fence,
        } = req;
        let (targets, mut peer_fences) =
            self.prepare_lease_targets(peer_ids, pool_id, buf_id, generation, acquire_fence)?;
        if targets.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "no live AHB consumer peers for lease",
            ));
        }

        let mut dispatched = 0usize;
        for ((peer_id, need_register, reg_seq, tx), peer_fence) in
            targets.into_iter().zip(peer_fences.drain(..))
        {
            let cmd = PeerTxCmd::Lease {
                need_register,
                reg_seq,
                req: AhbLeaseRequest {
                    pool_id,
                    buf_id,
                    generation,
                    handle: handle.clone(),
                    meta,
                    acquire_fence: peer_fence,
                },
            };
            if tx.send(cmd).is_ok() {
                dispatched += 1;
            } else {
                teardown_peer(&self.shared, peer_id);
            }
        }
        Ok(dispatched)
    }

    fn prepare_lease_targets(
        &self,
        peer_ids: &[u64],
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        acquire_fence: Option<OwnedFd>,
    ) -> io::Result<PreparedLeaseBatch<T::Handle>> {
        let mut guard = lock_unpoison(&self.shared.state);
        let key = (pool_id, buf_id, generation);
        if guard.leases.contains_key(&key) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("AHB lease ({pool_id}, {buf_id}, gen={generation}) already active"),
            ));
        }

        let mut live_pids = Vec::with_capacity(peer_ids.len());
        let mut holders = HashSet::with_capacity(peer_ids.len());
        for &pid in peer_ids {
            if guard.peers.contains_key(&pid) && holders.insert(pid) {
                live_pids.push(pid);
            }
        }
        if live_pids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }

        // Duplicate `acquire_fence` for all targets BEFORE mutating registration/lease state so
        // `EMFILE`/dup failures never silently drop synchronization or leave half-mutated state.
        let mut fences = Vec::with_capacity(live_pids.len());
        if let Some(fence) = acquire_fence {
            for _ in 1..live_pids.len() {
                let dup = fcntl_dupfd_cloexec(&fence, 0).map_err(io::Error::from)?;
                fences.push(Some(dup));
            }
            fences.push(Some(fence));
        } else {
            fences.resize_with(live_pids.len(), || None);
        }

        let mut targets = Vec::with_capacity(live_pids.len());
        for pid in live_pids {
            let peer = guard.peers.get_mut(&pid).expect("verified present");
            let (need_register, reg_seq) =
                if let Some(&existing_seq) = peer.registered.get(&(pool_id, buf_id)) {
                    (false, existing_seq)
                } else {
                    let seq = peer.next_reg_seq;
                    peer.next_reg_seq = peer.next_reg_seq.wrapping_add(1).max(1);
                    peer.registered.insert((pool_id, buf_id), seq);
                    (true, seq)
                };
            targets.push((pid, need_register, reg_seq, peer.tx.clone()));
        }
        guard.leases.insert(
            key,
            ActiveLease {
                holders,
                fences: Vec::new(),
            },
        );
        Ok((targets, fences))
    }

    /// Broadcasts `AhbCtrlMsg::Unregister { pool_id, buf_id, reg_seq }` to every peer that
    /// previously received `(pool_id, buf_id)` and clears its registration state.
    pub fn unregister_buffer(&self, pool_id: u64, buf_id: u64) {
        let targets: Vec<UnregisterTarget<T::Handle>> = {
            let mut guard = lock_unpoison(&self.shared.state);
            guard
                .peers
                .iter_mut()
                .filter_map(|(&pid, peer)| {
                    peer.registered
                        .remove(&(pool_id, buf_id))
                        .map(|reg_seq| (pid, reg_seq, peer.tx.clone()))
                })
                .collect()
        };
        for (pid, reg_seq, tx) in targets {
            if tx
                .send(PeerTxCmd::Unregister {
                    pool_id,
                    buf_id,
                    reg_seq,
                })
                .is_err()
            {
                teardown_peer(&self.shared, pid);
            }
        }
    }

    /// Returns `true` if `peer_id` is currently connected and healthy.
    pub fn has_peer(&self, peer_id: u64) -> bool {
        lock_unpoison(&self.shared.state)
            .peers
            .contains_key(&peer_id)
    }

    /// Explicitly disconnects `peer_id` and auto-releases all of its outstanding leases.
    pub fn remove_peer(&self, peer_id: u64) {
        teardown_peer(&self.shared, peer_id);
        self.reap_finished_threads();
    }

    fn reap_finished_threads(&self) {
        let mut finished = Vec::new();
        {
            let mut threads = lock_unpoison(&self.threads);
            let mut i = 0;
            while i < threads.len() {
                if threads[i].is_finished() {
                    finished.push(threads.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        }
        for handle in finished {
            let _ = handle.join();
        }
    }

    #[cfg(test)]
    pub(crate) fn tracked_thread_count(&self) -> usize {
        self.reap_finished_threads();
        lock_unpoison(&self.threads).len()
    }
}

impl<T: AhbTransport> Drop for AhbPoolSender<T> {
    fn drop(&mut self) {
        let peer_ids: Vec<u64> = lock_unpoison(&self.shared.state)
            .peers
            .keys()
            .copied()
            .collect();
        for pid in peer_ids {
            teardown_peer(&self.shared, pid);
        }
        let handles = std::mem::take(&mut *lock_unpoison(&self.threads));
        for h in handles {
            let _ = h.join();
        }
    }
}

fn run_peer_tx_worker<T: AhbTransport>(
    shared: &SenderShared<T>,
    peer_id: u64,
    ctrl_fd: BorrowedFd<'_>,
    side_fd: BorrowedFd<'_>,
    rx: &mpsc::Receiver<PeerTxCmd<T::Handle>>,
) {
    let mut ctrl_buf = [0u8; MAX_CTRL_MSG_LEN];
    while let Ok(cmd) = rx.recv() {
        let res = match cmd {
            PeerTxCmd::Lease {
                need_register,
                reg_seq,
                req,
            } => send_lease_cmd(
                shared,
                ctrl_fd,
                side_fd,
                &mut ctrl_buf,
                need_register,
                reg_seq,
                &req,
            ),
            PeerTxCmd::Unregister {
                pool_id,
                buf_id,
                reg_seq,
            } => {
                let len = AhbCtrlMsg::Unregister {
                    pool_id,
                    buf_id,
                    reg_seq,
                }
                .encode(&mut ctrl_buf);
                send_seqpacket_timeout(ctrl_fd, &ctrl_buf[..len], &[], shared.side_timeout)
                    .map(|_| ())
            }
        };
        if res.is_err() {
            teardown_peer(shared, peer_id);
            break;
        }
    }
}

fn send_lease_cmd<T: AhbTransport>(
    shared: &SenderShared<T>,
    ctrl_fd: BorrowedFd<'_>,
    side_fd: BorrowedFd<'_>,
    ctrl_buf: &mut [u8; MAX_CTRL_MSG_LEN],
    need_register: bool,
    reg_seq: u64,
    req: &AhbLeaseRequest<T::Handle>,
) -> io::Result<()> {
    if need_register {
        let desc = shared.transport.describe(&req.handle);
        let hdr = AhbSideHeader {
            magic: AHB_SIDE_MAGIC,
            pool_id: req.pool_id,
            buf_id: req.buf_id,
            reg_seq,
            width: desc.width,
            height: desc.height,
            format: desc.format,
            usage: desc.usage,
        };
        set_socket_timeout(side_fd, Timeout::Send, Some(shared.side_timeout))?;
        write_all_timeout(side_fd, &hdr.encode(), shared.side_timeout)?;
        shared
            .transport
            .send_handle(side_fd.as_raw_fd(), &req.handle)?;
    }

    let msg = AhbCtrlMsg::Frame {
        pool_id: req.pool_id,
        buf_id: req.buf_id,
        reg_seq,
        generation: req.generation,
        crop: req.meta.crop,
        dataspace: req.meta.dataspace,
        has_acquire_fence: req.acquire_fence.is_some(),
    };
    let len = msg.encode(ctrl_buf);
    if let Some(ref fence) = req.acquire_fence {
        send_seqpacket_timeout(
            ctrl_fd,
            &ctrl_buf[..len],
            &[fence.as_fd()],
            shared.side_timeout,
        )?;
    } else {
        send_seqpacket_timeout(ctrl_fd, &ctrl_buf[..len], &[], shared.side_timeout)?;
    }
    Ok(())
}

fn run_peer_rx_worker<T: AhbTransport>(
    shared: &SenderShared<T>,
    peer_id: u64,
    ctrl_fd: BorrowedFd<'_>,
    wake_r: BorrowedFd<'_>,
) {
    let mut buf = [0u8; MAX_CTRL_MSG_LEN];
    while let Ok(true) = poll_readable_or_wakeup(ctrl_fd, wake_r) {
        let Ok((n, mut fds)) = recv_seqpacket_with_fds(ctrl_fd, &mut buf, 1) else {
            break;
        };
        if n == 0 {
            break;
        }
        let Ok(AhbReplyMsg::Release {
            pool_id,
            buf_id,
            generation,
            has_release_fence,
        }) = AhbReplyMsg::decode(&buf[..n])
        else {
            break;
        };
        let fence = if has_release_fence {
            if fds.len() != 1 {
                break;
            }
            fds.pop()
        } else {
            if !fds.is_empty() {
                break;
            }
            None
        };
        release_lease_holder(shared, peer_id, (pool_id, buf_id, generation), fence);
    }
    teardown_peer(shared, peer_id);
}

fn release_lease_holder<T: AhbTransport>(
    shared: &SenderShared<T>,
    peer_id: u64,
    key: LeaseKey,
    fence: Option<OwnedFd>,
) {
    let completed = {
        let mut guard = lock_unpoison(&shared.state);
        let Some(lease) = guard.leases.get_mut(&key) else {
            return;
        };
        if !lease.holders.remove(&peer_id) {
            return;
        }
        if let Some(fd) = fence {
            lease.fences.push(fd);
        }
        if lease.holders.is_empty() {
            guard.leases.remove(&key).map(|l| l.fences)
        } else {
            None
        }
    };
    if let Some(fences) = completed {
        let merged = merge_fence_vec(fences);
        (shared.on_released)(key.0, key.1, key.2, merged);
    }
}

fn teardown_peer<T: AhbTransport>(shared: &SenderShared<T>, peer_id: u64) {
    let (peer_opt, completed) = {
        let mut guard = lock_unpoison(&shared.state);
        let peer_opt = guard.peers.remove(&peer_id);
        let mut done = Vec::new();
        guard.leases.retain(|&key, lease| {
            lease.holders.remove(&peer_id);
            if lease.holders.is_empty() {
                done.push((key, std::mem::take(&mut lease.fences)));
                false
            } else {
                true
            }
        });
        (peer_opt, done)
    };
    if let Some(peer) = peer_opt {
        shutdown_fd(peer.ctrl_fd.as_fd());
        shutdown_fd(peer.side_fd.as_fd());
        drop(peer);
    }
    for (key, fences) in completed {
        let merged = merge_fence_vec(fences);
        (shared.on_released)(key.0, key.1, key.2, merged);
    }
}

fn merge_fence_vec(fences: Vec<OwnedFd>) -> Option<OwnedFd> {
    let mut iter = fences.into_iter();
    let mut acc = iter.next()?;
    for next in iter {
        acc = merge_fences_or_wait(acc, next, FENCE_FALLBACK_TIMEOUT_MS);
    }
    Some(acc)
}
