//! Multi-resolution bounded RGBA8 `AHardwareBuffer` pool and lazy dedicated EGL blitter worker
//! (`asl-gfx-yuv-blit`) for lazily importing external YUV `AHardwareBuffer`s into gfxstream GLES.
//!
//! Keeping YUV->RGBA8 conversion on an isolated OS thread owning [`asl_media::egl_blitter::EglBlitter`]
//! prevents clobbering gfxstream RenderThread EGL contexts (since `EglBlitter::blit_ahb_to_ahb`
//! binds a surfaceless context without saving/restoring caller state) and avoids any lock cycle
//! with `FrameBuffer::m_lock` or `ImportedAhbStore`'s internal mutex.

use std::collections::VecDeque;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Arc, Mutex, Weak};

use asl_media::sync_fence::{merge_fences_or_wait, poll_fence};

use crate::pixel::{DRM_FORMAT_NV12, DRM_FORMAT_P010};
use crate::util::MutexUnpoisonExt;

/// Maximum pooled RGBA8 slots retained for any single `(width, height)` resolution.
pub const MAX_POOL_SLOTS_PER_RES: usize = 6;
/// Maximum pooled RGBA8 slots retained across all resolutions (e.g. concurrent 1080p video + 720p camera).
pub const MAX_TOTAL_POOLED_SLOTS: usize = 12;
/// Hard cap on transient unpooled overflow slots when all pooled slots for a resolution are pinned.
pub const MAX_TRANSIENT_OVERFLOW_SLOTS: usize = 4;

const FENCE_FALLBACK_TIMEOUT_MS: i32 = 2_000;

pub fn is_yuv_fourcc(drm_fourcc: u32) -> bool {
    matches!(drm_fourcc, DRM_FORMAT_NV12 | DRM_FORMAT_P010)
}

/// Shared read-fence sink attached to one checked-out RGBA8 slot so gfxstream's GLES consumer
/// release fences merge into the slot before it is reused for a future YUV blit.
pub struct PooledRgbaSlot<H> {
    width: u32,
    height: u32,
    handle: H,
    pooled: bool,
    last_read_fence: Mutex<Option<OwnedFd>>,
}

impl<H> PooledRgbaSlot<H> {
    pub fn handle(&self) -> &H {
        &self.handle
    }

    pub fn record_read_fence(&self, fence: OwnedFd) {
        let mut pending = fence;
        loop {
            let existing = {
                let mut guard = self.last_read_fence.lock_unpoison();
                match guard.take() {
                    Some(prev) => prev,
                    None => {
                        *guard = Some(pending);
                        return;
                    }
                }
            };
            // Merge/wait strictly outside `last_read_fence` mutex so fallback polling never blocks
            // concurrent slot checks.
            pending = merge_fences_or_wait(existing, pending, FENCE_FALLBACK_TIMEOUT_MS);
        }
    }

    fn take_last_read_fence(&self) -> Option<OwnedFd> {
        self.last_read_fence.lock_unpoison().take()
    }

    fn is_read_fence_signaled_or_none(&self) -> bool {
        let mut guard = self.last_read_fence.lock_unpoison();
        match guard.as_ref() {
            None => true,
            Some(fd) if poll_fence(fd.as_fd(), 0).unwrap_or(false) => {
                *guard = None;
                true
            }
            Some(_) => false,
        }
    }
}

struct IdleEntry<H> {
    slot: Arc<PooledRgbaSlot<H>>,
    last_used_seq: u64,
}

struct PoolState<H> {
    seq: u64,
    idle: VecDeque<IdleEntry<H>>,
    active_pooled: Vec<(u32, u32)>,
    allocating_pooled: Vec<(u32, u32)>,
    active_overflow: usize,
    retired_handles: Vec<H>,
}

impl<H: Clone> PoolState<H> {
    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn count_res(&self, width: u32, height: u32) -> usize {
        let idle = self
            .idle
            .iter()
            .filter(|e| e.slot.width == width && e.slot.height == height)
            .count();
        let active = self
            .active_pooled
            .iter()
            .filter(|&&(w, h)| w == width && h == height)
            .count();
        let alloc = self
            .allocating_pooled
            .iter()
            .filter(|&&(w, h)| w == width && h == height)
            .count();
        idle + active + alloc
    }

    fn total_pooled(&self) -> usize {
        self.idle.len() + self.active_pooled.len() + self.allocating_pooled.len()
    }

    fn remove_one_res(list: &mut Vec<(u32, u32)>, width: u32, height: u32) {
        if let Some(pos) = list.iter().position(|&(w, h)| w == width && h == height) {
            list.swap_remove(pos);
        }
    }

    fn evict_lru_other_res(&mut self, keep_w: u32, keep_h: u32) -> Option<H> {
        let idx = self
            .idle
            .iter()
            .enumerate()
            .filter(|(_, e)| e.slot.width != keep_w || e.slot.height != keep_h)
            .min_by_key(|(_, e)| e.last_used_seq)
            .map(|(i, _)| i)?;
        let evicted = self.idle.remove(idx)?;
        Some(evicted.slot.handle.clone())
    }
}

/// Outcome of acquiring a target slot from [`RgbaBlitPool`].
pub struct AcquiredRgbaSlot<H: Clone + Send + Sync + 'static> {
    pub lease: RgbaSlotLease<H>,
    pub last_read_fence: Option<OwnedFd>,
    pub evicted_handles: Vec<H>,
}

/// RAII lease keeping one pooled or transient overflow RGBA8 slot checked out until its
/// `ColorBuffer` is destroyed on gfxstream, then returning it to [`RgbaBlitPool`].
pub struct RgbaSlotLease<H: Clone + Send + Sync + 'static> {
    pool: Weak<RgbaBlitPool<H>>,
    slot: Option<Arc<PooledRgbaSlot<H>>>,
}

impl<H: Clone + Send + Sync + 'static> RgbaSlotLease<H> {
    pub fn handle(&self) -> &H {
        self.slot
            .as_ref()
            .expect("RgbaSlotLease slot present until Drop")
            .handle()
    }

    pub fn fence_sink(&self) -> Arc<PooledRgbaSlot<H>> {
        Arc::clone(
            self.slot
                .as_ref()
                .expect("RgbaSlotLease slot present until Drop"),
        )
    }

    pub fn record_read_fence(&self, fence: OwnedFd) {
        if let Some(slot) = self.slot.as_ref() {
            slot.record_read_fence(fence);
        }
    }
}

impl<H: Clone + Send + Sync + 'static> Drop for RgbaSlotLease<H> {
    fn drop(&mut self) {
        let Some(slot) = self.slot.take() else {
            return;
        };
        if let Some(pool) = self.pool.upgrade() {
            pool.return_slot(slot);
        }
    }
}

/// Multi-resolution bounded LRU pool of RGBA8 target buffers with per-resolution and total limits.
pub struct RgbaBlitPool<H: Clone + Send + Sync + 'static> {
    max_per_res: usize,
    max_total: usize,
    max_overflow: usize,
    state: Mutex<PoolState<H>>,
}

enum SlotDecision<H> {
    Reuse(Arc<PooledRgbaSlot<H>>, Vec<H>),
    Allocate { pooled: bool, evicted: Vec<H> },
}

impl<H: Clone + Send + Sync + 'static> RgbaBlitPool<H> {
    pub fn new(max_per_res: usize, max_total: usize, max_overflow: usize) -> Arc<Self> {
        Arc::new(Self {
            max_per_res: max_per_res.max(1),
            max_total: max_total.max(max_per_res.max(1)),
            max_overflow,
            state: Mutex::new(PoolState {
                seq: 0,
                idle: VecDeque::new(),
                active_pooled: Vec::new(),
                allocating_pooled: Vec::new(),
                active_overflow: 0,
                retired_handles: Vec::new(),
            }),
        })
    }

    /// Drains handles retired by dropped overflow/evicted leases so the blitter thread can evict
    /// their cached `EGLImageKHR`/`FBO` entries before releasing the backing `AHardwareBuffer`.
    pub fn take_retired(&self) -> Vec<H> {
        std::mem::take(&mut self.state.lock_unpoison().retired_handles)
    }

    fn choose_slot_locked(&self, width: u32, height: u32) -> Result<SlotDecision<H>, String> {
        let mut st = self.state.lock_unpoison();
        // 1. Prefer an idle slot for `(width, height)` whose last read fence is already signaled.
        if let Some(pos) = st.idle.iter().position(|e| {
            e.slot.width == width
                && e.slot.height == height
                && e.slot.is_read_fence_signaled_or_none()
        }) {
            let entry = st.idle.remove(pos).expect("valid idle pos");
            st.active_pooled.push((width, height));
            return Ok(SlotDecision::Reuse(entry.slot, Vec::new()));
        }
        // 2. Grow up to `max_per_res`, evicting LRU idle slots of other resolutions if at `max_total`.
        let mut evicted = Vec::new();
        if st.count_res(width, height) < self.max_per_res {
            while st.total_pooled() >= self.max_total {
                let Some(h) = st.evict_lru_other_res(width, height) else {
                    break;
                };
                evicted.push(h);
            }
            if st.total_pooled() < self.max_total {
                st.allocating_pooled.push((width, height));
                return Ok(SlotDecision::Allocate {
                    pooled: true,
                    evicted,
                });
            }
        }
        // 3. Reuse oldest idle slot for `(width, height)` and wait GPU-side on its fence.
        if let Some(pos) = st
            .idle
            .iter()
            .position(|e| e.slot.width == width && e.slot.height == height)
        {
            let entry = st.idle.remove(pos).expect("valid idle pos");
            st.active_pooled.push((width, height));
            return Ok(SlotDecision::Reuse(entry.slot, evicted));
        }
        // 4. Bounded transient overflow when all pooled slots are actively pinned.
        if st.active_overflow < self.max_overflow {
            st.active_overflow += 1;
            return Ok(SlotDecision::Allocate {
                pooled: false,
                evicted,
            });
        }
        st.retired_handles.extend(evicted);
        Err(format!(
            "RGBA blit pool exhausted for {width}x{height} (total={}, overflow={})",
            st.total_pooled(),
            st.active_overflow
        ))
    }

    /// Acquires a matching `(width, height)` target slot (preferring already-signaled idle slots,
    /// then growing up to `max_per_res`/`max_total`, then oldest unsignaled idle slot, then
    /// bounded transient overflow). Allocates outside the pool lock.
    pub fn acquire_slot(
        self: &Arc<Self>,
        width: u32,
        height: u32,
        alloc: impl FnOnce(u32, u32) -> Result<H, String>,
    ) -> Result<AcquiredRgbaSlot<H>, String> {
        match self.choose_slot_locked(width, height)? {
            SlotDecision::Reuse(slot, evicted_handles) => {
                let last_read_fence = slot.take_last_read_fence();
                Ok(AcquiredRgbaSlot {
                    lease: RgbaSlotLease {
                        pool: Arc::downgrade(self),
                        slot: Some(slot),
                    },
                    last_read_fence,
                    evicted_handles,
                })
            }
            SlotDecision::Allocate { pooled, evicted } => {
                let handle = match alloc(width, height) {
                    Ok(h) => h,
                    Err(err) => {
                        let mut st = self.state.lock_unpoison();
                        if pooled {
                            PoolState::<H>::remove_one_res(
                                &mut st.allocating_pooled,
                                width,
                                height,
                            );
                        } else {
                            st.active_overflow = st.active_overflow.saturating_sub(1);
                        }
                        st.retired_handles.extend(evicted);
                        return Err(err);
                    }
                };
                if pooled {
                    let mut st = self.state.lock_unpoison();
                    PoolState::<H>::remove_one_res(&mut st.allocating_pooled, width, height);
                    st.active_pooled.push((width, height));
                }
                let slot = Arc::new(PooledRgbaSlot {
                    width,
                    height,
                    handle,
                    pooled,
                    last_read_fence: Mutex::new(None),
                });
                Ok(AcquiredRgbaSlot {
                    lease: RgbaSlotLease {
                        pool: Arc::downgrade(self),
                        slot: Some(slot),
                    },
                    last_read_fence: None,
                    evicted_handles: evicted,
                })
            }
        }
    }

    fn return_slot(&self, slot: Arc<PooledRgbaSlot<H>>) {
        let mut st = self.state.lock_unpoison();
        if !slot.pooled {
            st.active_overflow = st.active_overflow.saturating_sub(1);
            st.retired_handles.push(slot.handle.clone());
            return;
        }
        PoolState::<H>::remove_one_res(&mut st.active_pooled, slot.width, slot.height);
        if st.total_pooled() < self.max_total {
            let seq = st.next_seq();
            st.idle.push_back(IdleEntry {
                slot,
                last_used_seq: seq,
            });
        } else {
            st.retired_handles.push(slot.handle.clone());
        }
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
mod android_worker {
    use std::os::fd::OwnedFd;
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};

    use asl_media::egl_blitter::{AhbCacheKey, BlitTransform, EglBlitter};
    use asl_ndk_compat::ahb::OwnedAhb;
    use log::warn;
    use ndk_sys::{AHardwareBuffer_Format, AHardwareBuffer_UsageFlags};

    use crate::util::MutexUnpoisonExt;

    use super::{
        MAX_POOL_SLOTS_PER_RES, MAX_TOTAL_POOLED_SLOTS, MAX_TRANSIENT_OVERFLOW_SLOTS, RgbaBlitPool,
        RgbaSlotLease,
    };

    const FORMAT_RGBA8888: u32 = AHardwareBuffer_Format::AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM.0;
    const USAGE_GPU_SAMPLED: u64 =
        AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_SAMPLED_IMAGE.0;
    const USAGE_GPU_FB: u64 = AHardwareBuffer_UsageFlags::AHARDWAREBUFFER_USAGE_GPU_FRAMEBUFFER.0;

    pub(in crate::imported_ahb) struct BlittedRgba {
        pub(in crate::imported_ahb) slot_lease: RgbaSlotLease<OwnedAhb>,
        pub(in crate::imported_ahb) dst_acquire_fence: Option<OwnedFd>,
        pub(in crate::imported_ahb) src_release_fence: Option<OwnedFd>,
    }

    struct BlitJob {
        src_ahb: OwnedAhb,
        src_acquire_fence: Option<OwnedFd>,
        width: u32,
        height: u32,
        reply: mpsc::SyncSender<Result<BlittedRgba, String>>,
    }

    struct WorkerHandle {
        tx: mpsc::Sender<BlitJob>,
        join: JoinHandle<()>,
    }

    /// Lazily-spawned dedicated OS thread (`asl-gfx-yuv-blit`) owning `EglBlitter` and a
    /// multi-resolution bounded `RgbaBlitPool`.
    pub(in crate::imported_ahb) struct AndroidYuvBlitter {
        worker: Mutex<Option<WorkerHandle>>,
    }

    impl AndroidYuvBlitter {
        pub(in crate::imported_ahb) fn new() -> Self {
            Self {
                worker: Mutex::new(None),
            }
        }

        pub(in crate::imported_ahb) fn blit_to_rgba(
            &self,
            src_ahb: OwnedAhb,
            src_acquire_fence: Option<OwnedFd>,
            width: u32,
            height: u32,
        ) -> Result<BlittedRgba, String> {
            let tx = {
                let mut guard = self.worker.lock_unpoison();
                if let Some(ref handle) = *guard {
                    handle.tx.clone()
                } else {
                    let (tx, rx) = mpsc::channel::<BlitJob>();
                    let join = thread::Builder::new()
                        .name("asl-gfx-yuv-blit".to_owned())
                        .spawn(move || run_blit_worker(rx))
                        .map_err(|e| format!("spawn asl-gfx-yuv-blit failed: {e}"))?;
                    let cloned = tx.clone();
                    *guard = Some(WorkerHandle { tx, join });
                    cloned
                }
            };
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            tx.send(BlitJob {
                src_ahb,
                src_acquire_fence,
                width,
                height,
                reply: reply_tx,
            })
            .map_err(|_| "asl-gfx-yuv-blit worker stopped".to_owned())?;
            reply_rx
                .recv()
                .map_err(|_| "asl-gfx-yuv-blit reply channel closed".to_owned())?
        }
    }

    impl Drop for AndroidYuvBlitter {
        fn drop(&mut self) {
            if let Some(handle) = self.worker.lock_unpoison().take() {
                drop(handle.tx);
                let _ = handle.join.join();
            }
        }
    }

    fn allocate_rgba_ahb(width: u32, height: u32) -> Result<OwnedAhb, String> {
        OwnedAhb::allocate(
            width,
            height,
            FORMAT_RGBA8888,
            USAGE_GPU_FB | USAGE_GPU_SAMPLED,
        )
        .map_err(|e| format!("AHardwareBuffer_allocate({width}x{height} RGBA8): {e}"))
    }

    fn run_blit_worker(rx: mpsc::Receiver<BlitJob>) {
        let pool = RgbaBlitPool::<OwnedAhb>::new(
            MAX_POOL_SLOTS_PER_RES,
            MAX_TOTAL_POOLED_SLOTS,
            MAX_TRANSIENT_OVERFLOW_SLOTS,
        );
        let mut blitter: Option<EglBlitter> = None;

        while let Ok(job) = rx.recv() {
            let reply = job.reply;
            let res = process_blit_job(
                &pool,
                &mut blitter,
                &job.src_ahb,
                job.src_acquire_fence,
                job.width,
                job.height,
            );
            let _ = reply.send(res);
        }

        // Evict all retired/cached entries and drop `EglBlitter` on its creating thread.
        if let Some(b) = blitter.as_mut() {
            for retired in pool.take_retired() {
                b.evict(AhbCacheKey::from_ahb(&retired));
            }
        }
        drop(blitter);
    }

    fn process_blit_job(
        pool: &Arc<RgbaBlitPool<OwnedAhb>>,
        blitter: &mut Option<EglBlitter>,
        src_ahb: &OwnedAhb,
        src_acquire_fence: Option<OwnedFd>,
        width: u32,
        height: u32,
    ) -> Result<BlittedRgba, String> {
        let active = match blitter {
            Some(b) => b,
            None => match EglBlitter::create() {
                Ok(created) => blitter.insert(created),
                Err(err) => {
                    warn!("asl-gfx-yuv-blit EglBlitter::create failed: {err}");
                    return Err(err);
                }
            },
        };

        for retired in pool.take_retired() {
            active.evict(AhbCacheKey::from_ahb(&retired));
        }

        let acquired = pool.acquire_slot(width, height, allocate_rgba_ahb)?;
        for evicted in &acquired.evicted_handles {
            active.evict(AhbCacheKey::from_ahb(evicted));
        }

        let src_key = AhbCacheKey::from_ahb(src_ahb);
        let blit_res = active.blit_ahb_to_ahb(
            src_ahb,
            src_acquire_fence,
            acquired.lease.handle(),
            acquired.last_read_fence,
            width as i32,
            height as i32,
            BlitTransform::default(),
        );
        // Never pin transient decoder YUV AImages in `BlitterCache` (and avoid Mali-G76
        // EXTERNAL_OES retargeting quirks across NV12/P010 stride changes).
        active.evict(src_key);

        let fences = blit_res?;
        Ok(BlittedRgba {
            slot_lease: acquired.lease,
            dst_acquire_fence: fences.dst_acquire_fence,
            src_release_fence: fences.src_release_fence,
        })
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub(super) use android_worker::AndroidYuvBlitter;
