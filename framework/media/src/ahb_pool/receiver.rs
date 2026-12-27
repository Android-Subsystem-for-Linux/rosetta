//! Multi-peer persistent AHB pool receiver with strict `(peer_channel_id, pool_id, buf_id)`
//! namespace isolation, dedicated blocking side-channel framing validation, per-peer LRU eviction,
//! and non-blocking `Release` replies.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::seqpacket::{recv_seqpacket_with_fds, send_seqpacket_timeout};
use asl_foundation::sync::{CondvarUnpoisonExt, lock_unpoison};
use rustix::net::sockopt::Timeout;

use super::wire::{
    AHB_SIDE_MAGIC, AhbCtrlMsg, AhbReplyMsg, AhbSideHeader, MAX_CTRL_MSG_LEN, make_wakeup_pipe,
    poll_readable_or_wakeup, read_side_header_with_timeout, set_socket_timeout, shutdown_fd,
};
use super::{AhbBufferMeta, AhbTransport, DEFAULT_SIDE_IO_TIMEOUT, MAX_IMPORTED_PER_PEER};

type BufferKey = (u64, u64, u64); // (peer_channel_id, pool_id, buf_id)
type OnFrameFn<H> = Arc<dyn Fn(ReceivedAhbFrame<H>) + Send + Sync>;
type OnEvictedFn = Arc<dyn Fn(u64, u64, u64) + Send + Sync>;

/// Decoded frame lease delivered to a receiver consumer callback.
#[derive(Debug)]
pub struct ReceivedAhbFrame<H> {
    pub peer_channel_id: u64,
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub handle: H,
    pub buffer_meta: AhbBufferMeta,
    pub crop: [i32; 4],
    pub dataspace: i32,
    pub acquire_fence: Option<OwnedFd>,
}

struct ReplyCmd {
    pool_id: u64,
    buf_id: u64,
    generation: u64,
    release_fence: Option<OwnedFd>,
}

struct ImportedEntry<H> {
    handle: H,
    meta: AhbBufferMeta,
    reg_seq: u64,
    last_used_seq: u64,
    in_flight_leases: usize,
    unregistered: bool,
}

struct PeerState {
    reply_tx: mpsc::Sender<ReplyCmd>,
    ctrl_fd: Arc<OwnedFd>,
    side_fd: Arc<OwnedFd>,
    _side_wake_w: OwnedFd,
    _ctrl_wake_w: OwnedFd,
}

struct ReceiverState<H> {
    peers: HashMap<u64, PeerState>,
    imported: HashMap<BufferKey, ImportedEntry<H>>,
    /// Older registrations superseded on `side_fd` before their `Unregister` arrived on `ctrl_fd`.
    retired: HashMap<(BufferKey, u64), ImportedEntry<H>>,
    /// Highest `reg_seq` unregistered per `(peer_channel_id, pool_id, buf_id)`.
    unregistered_seq: HashMap<BufferKey, u64>,
    /// Active delivered leases mapping `(BufferKey, generation) -> reg_seq`.
    active_leases: HashMap<(BufferKey, u64), u64>,
    lru_seq: u64,
}

struct ReceiverShared<T: AhbTransport> {
    transport: Arc<T>,
    side_timeout: Duration,
    max_imported_per_peer: usize,
    on_frame: OnFrameFn<T::Handle>,
    on_evicted: OnEvictedFn,
    state: Mutex<ReceiverState<T::Handle>>,
    cv: Condvar,
}

/// Multi-peer consumer endpoint for the persistent cross-process AHB pool protocol.
pub struct AhbPoolReceiver<T: AhbTransport> {
    next_peer_channel_id: AtomicU64,
    shared: Arc<ReceiverShared<T>>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl<T: AhbTransport> AhbPoolReceiver<T> {
    /// Creates a new receiver using [`DEFAULT_SIDE_IO_TIMEOUT`] and [`MAX_IMPORTED_PER_PEER`].
    pub fn new(
        transport: Arc<T>,
        on_frame: impl Fn(ReceivedAhbFrame<T::Handle>) + Send + Sync + 'static,
        on_evicted: impl Fn(u64, u64, u64) + Send + Sync + 'static,
    ) -> Self {
        Self::with_config(
            transport,
            DEFAULT_SIDE_IO_TIMEOUT,
            MAX_IMPORTED_PER_PEER,
            on_frame,
            on_evicted,
        )
    }

    /// Creates a new receiver with explicit side-channel I/O timeout and per-peer cache cap.
    pub fn with_config(
        transport: Arc<T>,
        side_timeout: Duration,
        max_imported_per_peer: usize,
        on_frame: impl Fn(ReceivedAhbFrame<T::Handle>) + Send + Sync + 'static,
        on_evicted: impl Fn(u64, u64, u64) + Send + Sync + 'static,
    ) -> Self {
        Self {
            next_peer_channel_id: AtomicU64::new(1),
            shared: Arc::new(ReceiverShared {
                transport,
                side_timeout,
                max_imported_per_peer: max_imported_per_peer.max(1),
                on_frame: Arc::new(on_frame),
                on_evicted: Arc::new(on_evicted),
                state: Mutex::new(ReceiverState {
                    peers: HashMap::new(),
                    imported: HashMap::new(),
                    retired: HashMap::new(),
                    unregistered_seq: HashMap::new(),
                    active_leases: HashMap::new(),
                    lru_seq: 0,
                }),
                cv: Condvar::new(),
            }),
            threads: Mutex::new(Vec::new()),
        }
    }

    /// Attaches a producer peer (`ctrl_fd` `SOCK_SEQPACKET`, `side_fd` `SOCK_STREAM`) under a
    /// freshly allocated unique `peer_channel_id` starting at `1`.
    pub fn add_peer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> io::Result<u64> {
        self.reap_finished_threads();
        let peer_channel_id = self.next_peer_channel_id.fetch_add(1, Ordering::Relaxed);
        let (side_wake_r, side_wake_w) = make_wakeup_pipe()?;
        let (ctrl_wake_r, ctrl_wake_w) = make_wakeup_pipe()?;
        let (reply_tx, reply_rx) = mpsc::channel::<ReplyCmd>();
        let ctrl = Arc::new(ctrl_fd);
        let side = Arc::new(side_fd);

        {
            let mut guard = lock_unpoison(&self.shared.state);
            guard.peers.insert(
                peer_channel_id,
                PeerState {
                    reply_tx,
                    ctrl_fd: Arc::clone(&ctrl),
                    side_fd: Arc::clone(&side),
                    _side_wake_w: side_wake_w,
                    _ctrl_wake_w: ctrl_wake_w,
                },
            );
        }

        let side_handle = {
            let shared = Arc::clone(&self.shared);
            let side_fd = Arc::clone(&side);
            thread::Builder::new()
                .name(format!("asl-ahb-side-{peer_channel_id}"))
                .spawn(move || {
                    run_side_worker(
                        &shared,
                        peer_channel_id,
                        side_fd.as_fd(),
                        side_wake_r.as_fd(),
                    );
                })
                .inspect_err(|_| {
                    teardown_peer(&self.shared, peer_channel_id);
                })?
        };

        let ctrl_handle = {
            let shared = Arc::clone(&self.shared);
            let ctrl_fd = Arc::clone(&ctrl);
            match thread::Builder::new()
                .name(format!("asl-ahb-ctrl-{peer_channel_id}"))
                .spawn(move || {
                    run_ctrl_worker(
                        &shared,
                        peer_channel_id,
                        ctrl_fd.as_fd(),
                        ctrl_wake_r.as_fd(),
                    );
                }) {
                Ok(handle) => handle,
                Err(err) => {
                    teardown_peer(&self.shared, peer_channel_id);
                    let _ = side_handle.join();
                    return Err(err);
                }
            }
        };

        let reply_handle = {
            let shared = Arc::clone(&self.shared);
            match thread::Builder::new()
                .name(format!("asl-ahb-rep-{peer_channel_id}"))
                .spawn(move || run_reply_worker(&shared, peer_channel_id, ctrl.as_fd(), &reply_rx))
            {
                Ok(handle) => handle,
                Err(err) => {
                    teardown_peer(&self.shared, peer_channel_id);
                    let _ = side_handle.join();
                    let _ = ctrl_handle.join();
                    return Err(err);
                }
            }
        };

        let mut threads = lock_unpoison(&self.threads);
        threads.push(side_handle);
        threads.push(ctrl_handle);
        threads.push(reply_handle);
        Ok(peer_channel_id)
    }

    /// Releases a previously leased frame non-blockingly by enqueueing `AhbReplyMsg::Release`
    /// onto the peer's reply channel.
    pub fn release_lease(
        &self,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
        generation: u64,
        release_fence: Option<OwnedFd>,
    ) -> io::Result<()> {
        let (reply_tx, evicted_retired) = {
            let mut guard = lock_unpoison(&self.shared.state);
            let key = (peer_channel_id, pool_id, buf_id);
            let mut evicted_retired = false;
            if let Some(reg_seq) = guard.active_leases.remove(&(key, generation)) {
                if let Some(entry) = guard
                    .imported
                    .get_mut(&key)
                    .filter(|e| e.reg_seq == reg_seq)
                {
                    entry.in_flight_leases = entry.in_flight_leases.saturating_sub(1);
                } else if let Some(old) = guard.retired.get_mut(&(key, reg_seq)) {
                    old.in_flight_leases = old.in_flight_leases.saturating_sub(1);
                    if old.in_flight_leases == 0 && old.unregistered {
                        guard.retired.remove(&(key, reg_seq));
                        evicted_retired = true;
                    }
                }
            }
            (
                guard
                    .peers
                    .get(&peer_channel_id)
                    .map(|p| p.reply_tx.clone()),
                evicted_retired,
            )
        };
        if evicted_retired {
            (self.shared.on_evicted)(peer_channel_id, pool_id, buf_id);
        }
        let Some(tx) = reply_tx else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                format!("AHB peer channel {peer_channel_id} is not connected"),
            ));
        };
        tx.send(ReplyCmd {
            pool_id,
            buf_id,
            generation,
            release_fence,
        })
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("AHB peer channel {peer_channel_id} reply queue closed"),
            )
        })
    }

    /// Looks up a cached imported buffer strictly scoped to `(peer_channel_id, pool_id, buf_id)`.
    pub fn get_imported(
        &self,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
    ) -> Option<(T::Handle, AhbBufferMeta)> {
        let guard = lock_unpoison(&self.shared.state);
        guard
            .imported
            .get(&(peer_channel_id, pool_id, buf_id))
            .map(|e| (e.handle.clone(), e.meta))
    }

    /// Returns how many imported buffers are currently cached for `peer_channel_id`.
    pub fn imported_count(&self, peer_channel_id: u64) -> usize {
        lock_unpoison(&self.shared.state)
            .imported
            .keys()
            .filter(|(pid, _, _)| *pid == peer_channel_id)
            .count()
    }

    /// Returns `true` if `peer_channel_id` is currently connected and healthy.
    pub fn has_peer(&self, peer_channel_id: u64) -> bool {
        lock_unpoison(&self.shared.state)
            .peers
            .contains_key(&peer_channel_id)
    }

    /// Explicitly disconnects `peer_channel_id`, purging all of its cached entries and firing
    /// `on_evicted`.
    pub fn remove_peer(&self, peer_channel_id: u64) {
        teardown_peer(&self.shared, peer_channel_id);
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
    pub(crate) fn in_flight_leases(
        &self,
        peer_channel_id: u64,
        pool_id: u64,
        buf_id: u64,
    ) -> usize {
        let guard = lock_unpoison(&self.shared.state);
        let key = (peer_channel_id, pool_id, buf_id);
        let active = guard.imported.get(&key).map_or(0, |e| e.in_flight_leases);
        let retired: usize = guard
            .retired
            .iter()
            .filter(|((rk, _), _)| *rk == key)
            .map(|(_, e)| e.in_flight_leases)
            .sum();
        active + retired
    }

    #[cfg(test)]
    pub(crate) fn total_cached_count(&self, peer_channel_id: u64) -> usize {
        let guard = lock_unpoison(&self.shared.state);
        guard
            .imported
            .keys()
            .filter(|(pid, _, _)| *pid == peer_channel_id)
            .count()
            + guard
                .retired
                .keys()
                .filter(|((pid, _, _), _)| *pid == peer_channel_id)
                .count()
    }
}

impl<T: AhbTransport> Drop for AhbPoolReceiver<T> {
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

fn run_side_worker<T: AhbTransport>(
    shared: &ReceiverShared<T>,
    peer_channel_id: u64,
    side_fd: BorrowedFd<'_>,
    wake_r: BorrowedFd<'_>,
) {
    while let Ok(true) = poll_readable_or_wakeup(side_fd, wake_r) {
        let Ok(Some(hdr_bytes)) = read_side_header_with_timeout(side_fd, shared.side_timeout)
        else {
            break;
        };
        let hdr = AhbSideHeader::decode(&hdr_bytes);
        if hdr.magic != AHB_SIDE_MAGIC {
            break;
        }
        if set_socket_timeout(side_fd, Timeout::Recv, Some(shared.side_timeout)).is_err() {
            break;
        }
        let recv_res = shared.transport.recv_handle(side_fd.as_raw_fd());
        // Always clear SO_RCVTIMEO so idle waits on the next header never trip spurious timeouts.
        if set_socket_timeout(side_fd, Timeout::Recv, None).is_err() {
            break;
        }
        let Ok(handle) = recv_res else {
            break;
        };
        let meta = AhbBufferMeta {
            width: hdr.width,
            height: hdr.height,
            format: hdr.format,
            usage: hdr.usage,
        };
        let Ok(evicted) = insert_imported_entry(
            shared,
            peer_channel_id,
            hdr.pool_id,
            hdr.buf_id,
            hdr.reg_seq,
            handle,
            meta,
        ) else {
            break;
        };
        for (pool_id, buf_id) in evicted {
            (shared.on_evicted)(peer_channel_id, pool_id, buf_id);
        }
    }
    teardown_peer(shared, peer_channel_id);
}

fn insert_imported_entry<T: AhbTransport>(
    shared: &ReceiverShared<T>,
    peer_channel_id: u64,
    pool_id: u64,
    buf_id: u64,
    reg_seq: u64,
    handle: T::Handle,
    meta: AhbBufferMeta,
) -> Result<Vec<(u64, u64)>, ()> {
    let mut guard = lock_unpoison(&shared.state);
    if !guard.peers.contains_key(&peer_channel_id) {
        return Err(());
    }
    let key = (peer_channel_id, pool_id, buf_id);
    // Drop stale registrations whose `Unregister(reg_seq)` already arrived on `ctrl_fd`.
    if reg_seq > 0
        && guard
            .unregistered_seq
            .get(&key)
            .is_some_and(|&unreg| reg_seq <= unreg)
    {
        return Ok(Vec::new());
    }
    if reg_seq > 0
        && guard
            .imported
            .get(&key)
            .is_some_and(|existing| existing.reg_seq >= reg_seq)
    {
        return Ok(Vec::new());
    }

    let mut evicted = Vec::new();
    let total_peer_entries = guard
        .imported
        .keys()
        .filter(|(pid, _, _)| *pid == peer_channel_id)
        .count()
        + guard
            .retired
            .keys()
            .filter(|((pid, _, _), _)| *pid == peer_channel_id)
            .count();
    let will_grow = match guard.imported.get(&key) {
        None => true,
        Some(existing) => existing.reg_seq > 0 && reg_seq > existing.reg_seq,
    };
    if will_grow && total_peer_entries >= shared.max_imported_per_peer {
        let retired_victim = guard
            .retired
            .iter()
            .filter(|(((pid, _, _), _), entry)| {
                *pid == peer_channel_id && entry.in_flight_leases == 0
            })
            .min_by_key(|(_, entry)| entry.last_used_seq)
            .map(|(rk, _)| *rk);
        if let Some(victim_rk) = retired_victim {
            guard.retired.remove(&victim_rk);
        } else {
            let victim = guard
                .imported
                .iter()
                .filter(|&(k, entry)| {
                    k.0 == peer_channel_id && *k != key && entry.in_flight_leases == 0
                })
                .min_by_key(|(_, entry)| entry.last_used_seq)
                .map(|(k, _)| *k);
            let Some(victim_key) = victim else {
                return Err(());
            };
            guard.imported.remove(&victim_key);
            evicted.push((victim_key.1, victim_key.2));
        }
    }
    guard.lru_seq = guard.lru_seq.wrapping_add(1);
    let seq = guard.lru_seq;
    let prev = guard.imported.remove(&key);
    if let Some(old) = prev {
        if old.reg_seq > 0 && reg_seq > old.reg_seq {
            // Keep superseded handle (with its own independent refcount) until drained on ctrl_fd.
            guard.retired.insert((key, old.reg_seq), old);
        } else {
            evicted.push((pool_id, buf_id));
        }
    }
    guard.imported.insert(
        key,
        ImportedEntry {
            handle,
            meta,
            reg_seq,
            last_used_seq: seq,
            in_flight_leases: 0,
            unregistered: false,
        },
    );
    shared.cv.notify_all();
    Ok(evicted)
}

fn run_ctrl_worker<T: AhbTransport>(
    shared: &ReceiverShared<T>,
    peer_channel_id: u64,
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
        let Ok(msg) = AhbCtrlMsg::decode(&buf[..n]) else {
            break;
        };
        match msg {
            AhbCtrlMsg::Frame {
                pool_id,
                buf_id,
                reg_seq,
                generation,
                crop,
                dataspace,
                has_acquire_fence,
            } => {
                let acquire_fence = if has_acquire_fence {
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
                let Some((handle, buffer_meta)) = acquire_imported_for_frame(
                    shared,
                    peer_channel_id,
                    pool_id,
                    buf_id,
                    reg_seq,
                    generation,
                ) else {
                    break;
                };
                (shared.on_frame)(ReceivedAhbFrame {
                    peer_channel_id,
                    pool_id,
                    buf_id,
                    generation,
                    handle,
                    buffer_meta,
                    crop,
                    dataspace,
                    acquire_fence,
                });
            }
            AhbCtrlMsg::Unregister {
                pool_id,
                buf_id,
                reg_seq,
            } => {
                if !fds.is_empty() {
                    break;
                }
                let key = (peer_channel_id, pool_id, buf_id);
                let removed = {
                    let mut guard = lock_unpoison(&shared.state);
                    if reg_seq > 0 {
                        let entry = guard.unregistered_seq.entry(key).or_insert(0);
                        *entry = (*entry).max(reg_seq);
                    }
                    let mut any_removed = false;
                    let prev_retired = guard.retired.len();
                    guard.retired.retain(|&(rk, rseq), entry| {
                        if rk == key && (reg_seq == 0 || rseq <= reg_seq) {
                            if entry.in_flight_leases == 0 {
                                return false;
                            }
                            entry.unregistered = true;
                        }
                        true
                    });
                    if guard.retired.len() < prev_retired {
                        any_removed = true;
                    }
                    let evict_active = guard
                        .imported
                        .get(&key)
                        .is_some_and(|e| reg_seq == 0 || e.reg_seq <= reg_seq);
                    if evict_active {
                        guard.imported.remove(&key);
                        any_removed = true;
                    }
                    any_removed
                };
                if removed {
                    (shared.on_evicted)(peer_channel_id, pool_id, buf_id);
                }
            }
        }
    }
    teardown_peer(shared, peer_channel_id);
}

fn acquire_imported_for_frame<T: AhbTransport>(
    shared: &ReceiverShared<T>,
    peer_channel_id: u64,
    pool_id: u64,
    buf_id: u64,
    reg_seq: u64,
    generation: u64,
) -> Option<(T::Handle, AhbBufferMeta)> {
    let key = (peer_channel_id, pool_id, buf_id);
    let deadline = Instant::now() + shared.side_timeout;
    let mut guard = lock_unpoison(&shared.state);
    loop {
        if !guard.peers.contains_key(&peer_channel_id) {
            return None;
        }
        if reg_seq > 0
            && guard
                .retired
                .get(&(key, reg_seq))
                .is_some_and(|e| !e.unregistered)
        {
            guard.lru_seq = guard.lru_seq.wrapping_add(1);
            let seq = guard.lru_seq;
            let res = {
                let old = guard.retired.get_mut(&(key, reg_seq))?;
                old.in_flight_leases += 1;
                old.last_used_seq = seq;
                (old.handle.clone(), old.meta)
            };
            guard.active_leases.insert((key, generation), reg_seq);
            return Some(res);
        }
        if guard
            .imported
            .get(&key)
            .is_some_and(|e| reg_seq == 0 || e.reg_seq == reg_seq)
        {
            guard.lru_seq = guard.lru_seq.wrapping_add(1);
            let seq = guard.lru_seq;
            let (entry_reg_seq, res) = {
                let entry = guard.imported.get_mut(&key)?;
                entry.in_flight_leases += 1;
                entry.last_used_seq = seq;
                (entry.reg_seq, (entry.handle.clone(), entry.meta))
            };
            guard.active_leases.insert((key, generation), entry_reg_seq);
            return Some(res);
        }
        let rem = deadline.checked_duration_since(Instant::now())?;
        let (next_guard, timeout) = shared.cv.wait_timeout_unpoison(guard, rem);
        guard = next_guard;
        if timeout.timed_out()
            && !(reg_seq > 0
                && guard
                    .retired
                    .get(&(key, reg_seq))
                    .is_some_and(|e| !e.unregistered))
            && !guard
                .imported
                .get(&key)
                .is_some_and(|e| reg_seq == 0 || e.reg_seq == reg_seq)
        {
            return None;
        }
    }
}

fn run_reply_worker<T: AhbTransport>(
    shared: &ReceiverShared<T>,
    peer_channel_id: u64,
    ctrl_fd: BorrowedFd<'_>,
    reply_rx: &mpsc::Receiver<ReplyCmd>,
) {
    while let Ok(cmd) = reply_rx.recv() {
        let msg = AhbReplyMsg::Release {
            pool_id: cmd.pool_id,
            buf_id: cmd.buf_id,
            generation: cmd.generation,
            has_release_fence: cmd.release_fence.is_some(),
        };
        let wire = msg.encode();
        let res = if let Some(ref fence) = cmd.release_fence {
            send_seqpacket_timeout(ctrl_fd, &wire, &[fence.as_fd()], shared.side_timeout)
        } else {
            send_seqpacket_timeout(ctrl_fd, &wire, &[], shared.side_timeout)
        };
        if res.is_err() {
            teardown_peer(shared, peer_channel_id);
            break;
        }
    }
}

fn teardown_peer<T: AhbTransport>(shared: &ReceiverShared<T>, peer_channel_id: u64) {
    let (peer_opt, evicted) = {
        let mut guard = lock_unpoison(&shared.state);
        let peer_opt = guard.peers.remove(&peer_channel_id);
        let mut purged = Vec::new();
        guard.imported.retain(|&(pid, pool_id, buf_id), _| {
            if pid == peer_channel_id {
                purged.push((pool_id, buf_id));
                false
            } else {
                true
            }
        });
        guard
            .retired
            .retain(|&((pid, _, _), _), _| pid != peer_channel_id);
        guard
            .unregistered_seq
            .retain(|&(pid, _, _), _| pid != peer_channel_id);
        guard
            .active_leases
            .retain(|&((pid, _, _), _), _| pid != peer_channel_id);
        shared.cv.notify_all();
        (peer_opt, purged)
    };
    if let Some(peer) = peer_opt {
        shutdown_fd(peer.ctrl_fd.as_fd());
        shutdown_fd(peer.side_fd.as_fd());
        drop(peer);
    }
    for (pool_id, buf_id) in evicted {
        (shared.on_evicted)(peer_channel_id, pool_id, buf_id);
    }
}
