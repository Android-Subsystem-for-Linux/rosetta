//! Generic 4-slot upright hardware buffer pool and multi-consumer AHB lease tracker.
//!
//! Parameterized over [`asl_media::ahb_pool::AhbTransport`] so host unit tests exercise the exact
//! same slot pinning, multi-peer unique lease generations, and release-fence merging used with
//! Android `AHardwareBuffer`s and `EglBlitter`.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use asl_dbus::{Errno, errno_to_dbus, io_err_to_dbus};
use asl_foundation::sync::lock_unpoison;
use asl_media::ahb_pool::{AhbFrameMeta, AhbLeaseRequest, AhbPoolSender, AhbTransport};
use asl_media::sync_fence::merge_fences_or_wait;
use rustix::io::fcntl_dupfd_cloexec;

/// Number of upright target AHB slots allocated per active `HW_AHB` camera stream.
pub const HW_POOL_SLOTS: usize = 4;

const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

/// Lock-free packed `(rotation_deg, mirror_h)` transform updated dynamically on orientation changes.
pub struct HwTransformState(AtomicU64);

impl HwTransformState {
    pub fn new(rotation_deg: u32, mirror_h: bool) -> Self {
        Self(AtomicU64::new(Self::pack(rotation_deg, mirror_h)))
    }

    pub fn store(&self, rotation_deg: u32, mirror_h: bool) {
        self.0
            .store(Self::pack(rotation_deg, mirror_h), Ordering::Release);
    }

    pub fn load(&self) -> (u32, bool) {
        let bits = self.0.load(Ordering::Acquire);
        ((bits & 0xffff_ffff) as u32, (bits >> 32) != 0)
    }

    fn pack(rotation_deg: u32, mirror_h: bool) -> u64 {
        u64::from(rotation_deg) | (u64::from(mirror_h) << 32)
    }
}

/// Metadata returned by `dev.asl.Camera1.LeaseSlot` after leasing a held HW frame to a peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeasedFrameInfo {
    pub pool_id: u64,
    pub buf_id: u64,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
}

struct UprightSlot<H> {
    buf_id: u64,
    handle: H,
    width: u32,
    height: u32,
    frame_gen: u64,
    writing: bool,
    client_refs: usize,
    in_flight_leases: usize,
    acquire_fence: Option<OwnedFd>,
    last_release_fence: Option<OwnedFd>,
}

type SlotAllocator<H> = Box<dyn Fn(usize) -> Result<H, String> + Send + Sync>;

struct PoolInner<H> {
    slots: Vec<UprightSlot<H>>,
    allocating: usize,
}

/// Lazily allocated pool of upright target buffers shared across all `HW_AHB` subscribers of a camera.
pub struct UprightPool<T: AhbTransport> {
    pool_id: u64,
    max_slots: usize,
    width: u32,
    height: u32,
    alloc_handle: SlotAllocator<T::Handle>,
    inner: Mutex<PoolInner<T::Handle>>,
}

/// Write ticket granting exclusive GPU write access to one free slot of [`UprightPool`].
pub struct AcquiredWriteSlot<T: AhbTransport> {
    pub slot_idx: usize,
    pub buf_id: u64,
    pub handle: T::Handle,
    pub width: u32,
    pub height: u32,
    pub last_release_fence: Option<OwnedFd>,
}

impl<T: AhbTransport> UprightPool<T> {
    pub fn new(
        pool_id: u64,
        max_slots: usize,
        width: u32,
        height: u32,
        alloc_handle: impl Fn(usize) -> Result<T::Handle, String> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            pool_id,
            max_slots,
            width,
            height,
            alloc_handle: Box::new(alloc_handle),
            inner: Mutex::new(PoolInner {
                slots: Vec::with_capacity(max_slots),
                allocating: 0,
            }),
        })
    }

    pub fn pool_id(&self) -> u64 {
        self.pool_id
    }

    pub fn slot_buf_ids(&self) -> Vec<u64> {
        lock_unpoison(&self.inner)
            .slots
            .iter()
            .map(|s| s.buf_id)
            .collect()
    }

    /// Claims the least-recently-used free slot (`!writing && client_refs == 0 && in_flight_leases == 0`),
    /// or lazily allocates a new slot outside the pool lock if fewer than `max_slots` exist.
    pub fn try_acquire_write_slot(&self) -> Result<Option<AcquiredWriteSlot<T>>, String> {
        let alloc_idx = {
            let mut inner = lock_unpoison(&self.inner);
            if let Some(idx) = inner
                .slots
                .iter()
                .enumerate()
                .filter(|(_, s)| !s.writing && s.client_refs == 0 && s.in_flight_leases == 0)
                .min_by_key(|(_, s)| s.frame_gen)
                .map(|(i, _)| i)
            {
                let slot = &mut inner.slots[idx];
                slot.writing = true;
                slot.acquire_fence = None;
                return Ok(Some(AcquiredWriteSlot {
                    slot_idx: idx,
                    buf_id: slot.buf_id,
                    handle: slot.handle.clone(),
                    width: slot.width,
                    height: slot.height,
                    last_release_fence: slot.last_release_fence.take(),
                }));
            }
            let total = inner.slots.len() + inner.allocating;
            if total >= self.max_slots {
                return Ok(None);
            }
            inner.allocating += 1;
            total
        };

        let handle = match (self.alloc_handle)(alloc_idx) {
            Ok(h) => h,
            Err(err) => {
                lock_unpoison(&self.inner).allocating -= 1;
                return Err(err);
            }
        };

        let mut inner = lock_unpoison(&self.inner);
        inner.allocating -= 1;
        let slot_idx = inner.slots.len();
        let buf_id = slot_idx as u64;
        inner.slots.push(UprightSlot {
            buf_id,
            handle: handle.clone(),
            width: self.width,
            height: self.height,
            frame_gen: 0,
            writing: true,
            client_refs: 0,
            in_flight_leases: 0,
            acquire_fence: None,
            last_release_fence: None,
        });
        Ok(Some(AcquiredWriteSlot {
            slot_idx,
            buf_id,
            handle,
            width: self.width,
            height: self.height,
            last_release_fence: None,
        }))
    }

    /// Cancels an acquired write ticket if blitting failed before producing a valid frame.
    pub fn abort_write_slot(&self, slot_idx: usize, restore_fence: Option<OwnedFd>) {
        let mut inner = lock_unpoison(&self.inner);
        if let Some(slot) = inner.slots.get_mut(slot_idx) {
            slot.writing = false;
            if let Some(fence) = restore_fence {
                slot.last_release_fence = Some(fence);
            }
        }
    }

    /// Commits a freshly rendered slot and returns a pinned [`HwFrameRef`] (`client_refs += 1`).
    pub fn commit_write_slot(
        self: &Arc<Self>,
        slot_idx: usize,
        acquire_fence: Option<OwnedFd>,
    ) -> HwFrameRef<T> {
        let (buf_id, frame_gen, width, height) = {
            let mut inner = lock_unpoison(&self.inner);
            let slot = &mut inner.slots[slot_idx];
            slot.writing = false;
            slot.frame_gen = slot.frame_gen.wrapping_add(1).max(1);
            slot.client_refs += 1;
            slot.acquire_fence = acquire_fence;
            (slot.buf_id, slot.frame_gen, slot.width, slot.height)
        };
        HwFrameRef {
            pool_id: self.pool_id,
            buf_id,
            frame_gen,
            width,
            height,
            backing: HwFrameBacking::PoolSlot {
                pool: Arc::clone(self),
                slot_idx,
            },
        }
    }

    fn inc_client_ref(&self, slot_idx: usize) {
        let mut inner = lock_unpoison(&self.inner);
        if let Some(slot) = inner.slots.get_mut(slot_idx) {
            slot.client_refs += 1;
        }
    }

    fn dec_client_ref(&self, slot_idx: usize) {
        let mut inner = lock_unpoison(&self.inner);
        if let Some(slot) = inner.slots.get_mut(slot_idx) {
            slot.client_refs = slot.client_refs.saturating_sub(1);
        }
    }

    fn pin_for_lease(
        &self,
        slot_idx: usize,
        expected_gen: u64,
    ) -> Option<(T::Handle, Option<OwnedFd>)> {
        let mut inner = lock_unpoison(&self.inner);
        let slot = inner.slots.get_mut(slot_idx)?;
        if slot.frame_gen != expected_gen {
            return None;
        }
        slot.in_flight_leases += 1;
        let dup_fence = slot
            .acquire_fence
            .as_ref()
            .and_then(|f| fcntl_dupfd_cloexec(f, 0).ok());
        Some((slot.handle.clone(), dup_fence))
    }

    fn dup_acquire_fence(&self, slot_idx: usize, expected_gen: u64) -> Option<OwnedFd> {
        let inner = lock_unpoison(&self.inner);
        let slot = inner.slots.get(slot_idx)?;
        if slot.frame_gen != expected_gen {
            return None;
        }
        slot.acquire_fence
            .as_ref()
            .and_then(|f| fcntl_dupfd_cloexec(f, 0).ok())
    }

    fn release_lease(&self, slot_idx: usize, release_fence: Option<OwnedFd>) {
        let mut pending = release_fence;
        loop {
            let to_merge = {
                let mut inner = lock_unpoison(&self.inner);
                let Some(slot) = inner.slots.get_mut(slot_idx) else {
                    return;
                };
                match pending.take() {
                    None => {
                        slot.in_flight_leases = slot.in_flight_leases.saturating_sub(1);
                        return;
                    }
                    Some(fd) => {
                        if let Some(existing) = slot.last_release_fence.take() {
                            (existing, fd)
                        } else {
                            slot.last_release_fence = Some(fd);
                            slot.in_flight_leases = slot.in_flight_leases.saturating_sub(1);
                            return;
                        }
                    }
                }
            };
            // Merge/wait strictly outside `self.inner` lock so fallback polling never blocks
            // concurrent pool queries or acquisitions.
            pending = Some(merge_fences_or_wait(
                to_merge.0,
                to_merge.1,
                FENCE_FALLBACK_TIMEOUT_MS,
            ));
        }
    }

    /// Reads whether a slot has an attached `last_release_fence` (host test helper).
    #[cfg(test)]
    pub fn has_last_release_fence(&self, slot_idx: usize) -> bool {
        lock_unpoison(&self.inner)
            .slots
            .get(slot_idx)
            .is_some_and(|s| s.last_release_fence.is_some())
    }

    /// Returns `(client_refs, in_flight_leases)` for `slot_idx` (host test helper).
    #[cfg(test)]
    pub fn slot_counts(&self, slot_idx: usize) -> (usize, usize) {
        lock_unpoison(&self.inner)
            .slots
            .get(slot_idx)
            .map_or((0, 0), |s| (s.client_refs, s.in_flight_leases))
    }

    /// Returns the number of slots actually allocated so far (host test helper).
    #[cfg(test)]
    pub fn allocated_slots(&self) -> usize {
        lock_unpoison(&self.inner).slots.len()
    }
}

type ReleaseFenceFn = Box<dyn Fn(OwnedFd) + Send + Sync>;

/// Direct zero-blit passthrough frame keeping its source `OwnedAImage` alive until all clients and
/// downstream AHB leases drop, forwarding every consumer release fence to `AImage_deleteAsync`.
pub struct PassthroughFrame<H> {
    pub handle: H,
    acquire_fence: Mutex<Option<OwnedFd>>,
    on_release_fence: ReleaseFenceFn,
}

impl<H> PassthroughFrame<H> {
    pub fn new(
        handle: H,
        acquire_fence: Option<OwnedFd>,
        on_release_fence: impl Fn(OwnedFd) + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            handle,
            acquire_fence: Mutex::new(acquire_fence),
            on_release_fence: Box::new(on_release_fence),
        })
    }

    fn dup_acquire_fence(&self) -> Option<OwnedFd> {
        lock_unpoison(&self.acquire_fence)
            .as_ref()
            .and_then(|f| fcntl_dupfd_cloexec(f, 0).ok())
    }

    fn record_release_fence(&self, fence: OwnedFd) {
        (self.on_release_fence)(fence);
    }
}

enum HwFrameBacking<T: AhbTransport> {
    PoolSlot {
        pool: Arc<UprightPool<T>>,
        slot_idx: usize,
    },
    Passthrough(Arc<PassthroughFrame<T::Handle>>),
}

/// RAII reference to one published hardware camera frame (either a pinned upright pool slot or a
/// zero-blit passthrough frame). Cloning increments pinning; dropping releases it cleanly.
pub struct HwFrameRef<T: AhbTransport> {
    pub pool_id: u64,
    pub buf_id: u64,
    pub frame_gen: u64,
    pub width: u32,
    pub height: u32,
    backing: HwFrameBacking<T>,
}

impl<T: AhbTransport> HwFrameRef<T> {
    /// Creates a frame reference wrapping a direct zero-blit passthrough buffer.
    pub fn from_passthrough(
        pool_id: u64,
        buf_id: u64,
        frame_gen: u64,
        width: u32,
        height: u32,
        frame: Arc<PassthroughFrame<T::Handle>>,
    ) -> Self {
        Self {
            pool_id,
            buf_id,
            frame_gen,
            width,
            height,
            backing: HwFrameBacking::Passthrough(frame),
        }
    }

    /// Duplicates the hardware `acquire_fence` FD for sending in `dev.asl.Camera1.FrameReady`.
    pub fn dup_acquire_fence(&self) -> Option<OwnedFd> {
        match &self.backing {
            HwFrameBacking::PoolSlot { pool, slot_idx } => {
                pool.dup_acquire_fence(*slot_idx, self.frame_gen)
            }
            HwFrameBacking::Passthrough(pt) => pt.dup_acquire_fence(),
        }
    }
}

impl<T: AhbTransport> Clone for HwFrameRef<T> {
    fn clone(&self) -> Self {
        let backing = match &self.backing {
            HwFrameBacking::PoolSlot { pool, slot_idx } => {
                pool.inc_client_ref(*slot_idx);
                HwFrameBacking::PoolSlot {
                    pool: Arc::clone(pool),
                    slot_idx: *slot_idx,
                }
            }
            HwFrameBacking::Passthrough(pt) => HwFrameBacking::Passthrough(Arc::clone(pt)),
        };
        Self {
            pool_id: self.pool_id,
            buf_id: self.buf_id,
            frame_gen: self.frame_gen,
            width: self.width,
            height: self.height,
            backing,
        }
    }
}

impl<T: AhbTransport> Drop for HwFrameRef<T> {
    fn drop(&mut self) {
        if let HwFrameBacking::PoolSlot { pool, slot_idx } = &self.backing {
            pool.dec_client_ref(*slot_idx);
        }
    }
}

enum ActiveLeaseTarget<T: AhbTransport> {
    PoolSlot {
        pool: Arc<UprightPool<T>>,
        slot_idx: usize,
    },
    Passthrough(Arc<PassthroughFrame<T::Handle>>),
}

/// Tracks active cross-process AHB leases and routes `AhbPoolSender::on_released` fences back to
/// the originating upright pool slot or passthrough `OwnedAImage`.
pub struct HwLeaseTracker<T: AhbTransport> {
    next_lease_gen: AtomicU64,
    active: Mutex<HashMap<(u64, u64, u64), ActiveLeaseTarget<T>>>,
}

impl<T: AhbTransport> Default for HwLeaseTracker<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: AhbTransport> HwLeaseTracker<T> {
    pub fn new() -> Self {
        Self {
            next_lease_gen: AtomicU64::new(1),
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Leases `frame` to `peer_id` under a fresh unique `generation` so concurrent multi-consumer
    /// leases of the same upright slot never collide in `AhbPoolSender`.
    pub fn lease_frame(
        &self,
        sender: &AhbPoolSender<T>,
        peer_id: u64,
        frame: &HwFrameRef<T>,
    ) -> asl_dbus::Result<LeasedFrameInfo> {
        let lease_gen = self.next_lease_gen.fetch_add(1, Ordering::Relaxed);
        let (handle, acquire_fence, target) = match &frame.backing {
            HwFrameBacking::PoolSlot { pool, slot_idx } => {
                let Some((handle, fence)) = pool.pin_for_lease(*slot_idx, frame.frame_gen) else {
                    return Err(errno_to_dbus(Errno::ENOENT));
                };
                (
                    handle,
                    fence,
                    ActiveLeaseTarget::PoolSlot {
                        pool: Arc::clone(pool),
                        slot_idx: *slot_idx,
                    },
                )
            }
            HwFrameBacking::Passthrough(pt) => (
                pt.handle.clone(),
                pt.dup_acquire_fence(),
                ActiveLeaseTarget::Passthrough(Arc::clone(pt)),
            ),
        };

        let key = (frame.pool_id, frame.buf_id, lease_gen);
        lock_unpoison(&self.active).insert(key, target);

        let req = AhbLeaseRequest {
            pool_id: frame.pool_id,
            buf_id: frame.buf_id,
            generation: lease_gen,
            handle,
            meta: AhbFrameMeta {
                crop: [0, 0, frame.width as i32, frame.height as i32],
                dataspace: 0,
            },
            acquire_fence,
        };
        if let Err(err) = sender.lease_to_peer(peer_id, req) {
            if let Some(target) = lock_unpoison(&self.active).remove(&key)
                && let ActiveLeaseTarget::PoolSlot { pool, slot_idx } = target
            {
                pool.release_lease(slot_idx, None);
            }
            return Err(io_err_to_dbus(&err));
        }
        Ok(LeasedFrameInfo {
            pool_id: frame.pool_id,
            buf_id: frame.buf_id,
            generation: lease_gen,
            width: frame.width,
            height: frame.height,
        })
    }

    /// Callback invoked by `AhbPoolSender::on_released` once a peer releases or disconnects.
    pub fn on_released(
        &self,
        pool_id: u64,
        buf_id: u64,
        lease_gen: u64,
        release_fence: Option<OwnedFd>,
    ) {
        let Some(target) = lock_unpoison(&self.active).remove(&(pool_id, buf_id, lease_gen)) else {
            return;
        };
        match target {
            ActiveLeaseTarget::PoolSlot { pool, slot_idx } => {
                pool.release_lease(slot_idx, release_fence);
            }
            ActiveLeaseTarget::Passthrough(pt) => {
                if let Some(fence) = release_fence {
                    pt.record_release_fence(fence);
                }
            }
        }
    }
}
