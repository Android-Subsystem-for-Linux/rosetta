//! Cross-process external `AHardwareBuffer` store mapping `0xC000_0000..=0xFFFF_FFFF` handles to
//! active `AhbPoolReceiver` leases for zero-copy KMS overlay scanout, `NativeEglPresenter`, and
//! gfxstream GLES `EGLImage` import.

#[path = "imported_ahb_blitter.rs"]
mod blitter;
#[path = "imported_ahb_lease.rs"]
mod lease;

#[cfg(test)]
#[path = "imported_ahb_tests.rs"]
mod tests;

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use asl_abi_kms::KmsImportExternalAhbReq;
use asl_media::ahb_pool::{AhbPoolReceiver, AhbTransport, ReceivedAhbFrame};

use crate::util::{CondvarUnpoisonExt, MutexUnpoisonExt};

pub use self::blitter::{
    AcquiredRgbaSlot, MAX_POOL_SLOTS_PER_RES, MAX_TOTAL_POOLED_SLOTS, MAX_TRANSIENT_OVERFLOW_SLOTS,
    PooledRgbaSlot, RgbaBlitPool, RgbaSlotLease, is_yuv_fourcc,
};
pub(crate) use self::lease::ahb_format_to_drm_fourcc;
pub use self::lease::{AcquiredLease, LeasePin};
use self::lease::{LeaseInner, LeaseKey, merge_optional_fences};

/// Disjoint handle space above Kumquat 3D resource IDs (`0x4000_0000..0x7FFF_FFFF`).
pub const NATIVE_2D_ID_BASE: u32 = 0x8000_0000;

/// Disjoint handle space above `NATIVE_2D_ID_BASE` (`0x8000_0000..0xBFFF_FFFF`).
pub const EXTERNAL_AHB_ID_BASE: u32 = 0xC000_0000;

const DEFAULT_FRAME_WAIT_TIMEOUT: Duration = Duration::from_millis(500);
const FRAME_WAIT_POLL_STEP: Duration = Duration::from_millis(50);
const MAX_STAGED_FRAMES: usize = 256;

type CloseGlFn = Arc<dyn Fn(u32) + Send + Sync>;

pub type ResolvedGfxstreamAhb<H> = (H, Option<OwnedFd>, u32, u32, u32);

pub fn is_external_ahb_handle(cb_handle: u32) -> bool {
    cb_handle >= EXTERNAL_AHB_ID_BASE
}

struct StagedFrame<H> {
    seq: u64,
    frame: ReceivedAhbFrame<H>,
}

struct ImportedEntry<T: AhbTransport> {
    active: Arc<LeaseInner<T>>,
    refs: usize,
    imported_to_gl: bool,
    gl_teardown_in_progress: bool,
    /// Checked-out pooled RGBA8 slot when this external handle's YUV AHB was lazily blitted for
    /// gfxstream GLES import (`None` for direct RGB imports such as camera upright AHBs).
    gl_rgba_slot: Option<RgbaSlotLease<T::Handle>>,
}

struct StoreState<T: AhbTransport> {
    next_id: u32,
    staged_seq: u64,
    staged: HashMap<LeaseKey, StagedFrame<T::Handle>>,
    entries: HashMap<u32, ImportedEntry<T>>,
}

struct StoreInner<T: AhbTransport> {
    state: Mutex<StoreState<T>>,
    cv: Condvar,
    receiver_weak: OnceLock<Weak<AhbPoolReceiver<T>>>,
}

enum StagedLookup<H> {
    AlreadyActive,
    Staged(ReceivedAhbFrame<H>),
}

/// Store owning `AhbPoolReceiver<T>` and mapping external AHB handles (`0xC000_0000..`) across
/// `KmsServer`, presenters, and gfxstream GLES `EGLImage` resolution.
pub struct ImportedAhbStore<T: AhbTransport> {
    // Drop `inner` before `receiver` so dropping entries can enqueue final Release replies before
    // `AhbPoolReceiver::drop` tears down sockets and joins worker threads.
    inner: Arc<StoreInner<T>>,
    receiver: Arc<AhbPoolReceiver<T>>,
    close_gl: CloseGlFn,
    wait_timeout: Duration,
    next_display_gen: AtomicU64,
}

impl<T: AhbTransport> ImportedAhbStore<T> {
    pub fn with_transport(
        transport: Arc<T>,
        close_gl: impl Fn(u32) + Send + Sync + 'static,
    ) -> Self {
        Self::with_config(transport, DEFAULT_FRAME_WAIT_TIMEOUT, close_gl)
    }

    pub fn with_config(
        transport: Arc<T>,
        wait_timeout: Duration,
        close_gl: impl Fn(u32) + Send + Sync + 'static,
    ) -> Self {
        let inner = Arc::new(StoreInner {
            state: Mutex::new(StoreState {
                next_id: EXTERNAL_AHB_ID_BASE,
                staged_seq: 0,
                staged: HashMap::new(),
                entries: HashMap::new(),
            }),
            cv: Condvar::new(),
            receiver_weak: OnceLock::new(),
        });

        let inner_frame = Arc::downgrade(&inner);
        let on_frame = move |frame: ReceivedAhbFrame<T::Handle>| {
            if let Some(st) = inner_frame.upgrade() {
                stage_received_frame(&st, frame);
            }
        };

        let inner_evict = Arc::downgrade(&inner);
        let on_evicted = move |peer_channel_id: u64, pool_id: u64, buf_id: u64| {
            if let Some(st) = inner_evict.upgrade() {
                let mut guard = st.state.lock_unpoison();
                guard
                    .staged
                    .retain(|&(pid, p, b, _), _| (pid, p, b) != (peer_channel_id, pool_id, buf_id));
                st.cv.notify_all();
            }
        };

        let receiver = Arc::new(AhbPoolReceiver::new(transport, on_frame, on_evicted));
        let _ = inner.receiver_weak.set(Arc::downgrade(&receiver));

        Self {
            inner,
            receiver,
            close_gl: Arc::new(close_gl),
            wait_timeout,
            next_display_gen: AtomicU64::new(1),
        }
    }

    /// Attaches an AHB producer peer (`ctrl_fd`, `side_fd`) and returns its `peer_channel_id`.
    pub fn attach_producer(&self, ctrl_fd: OwnedFd, side_fd: OwnedFd) -> Result<u64, i32> {
        self.receiver
            .add_peer(ctrl_fd, side_fd)
            .map_err(|err| err.raw_os_error().unwrap_or(libc::EIO))
    }

    /// Imports a newly leased external AHB (`existing_handle == 0`) or updates an existing mutable
    /// handle in place (`existing_handle != 0`), bumping its `display_generation`.
    pub fn import_external_ahb(
        &self,
        req: KmsImportExternalAhbReq,
        extra_acquire_fence: Option<OwnedFd>,
    ) -> Result<u32, i32> {
        let key: LeaseKey = (req.peer_channel_id, req.pool_id, req.buf_id, req.generation);
        let frame = match self.wait_for_staged_frame(key, req.existing_handle)? {
            StagedLookup::AlreadyActive => return Ok(req.existing_handle),
            StagedLookup::Staged(frame) => frame,
        };
        let lease = self.build_lease(req, frame, extra_acquire_fence)?;
        if req.existing_handle == 0 {
            let mut guard = self.inner.state.lock_unpoison();
            let id = alloc_external_id(&mut guard);
            guard.entries.insert(
                id,
                ImportedEntry {
                    active: lease,
                    refs: 1,
                    imported_to_gl: false,
                    gl_teardown_in_progress: false,
                    gl_rgba_slot: None,
                },
            );
            Ok(id)
        } else {
            self.update_existing_entry(req.existing_handle, lease)
        }
    }

    pub fn inc_ref(&self, handle: u32) -> bool {
        let mut guard = self.inner.state.lock_unpoison();
        let Some(entry) = guard.entries.get_mut(&handle).filter(|e| e.refs > 0) else {
            return false;
        };
        entry.refs = entry.refs.saturating_add(1);
        true
    }

    /// Decrements `handle`'s refcount, preserving two-phase GL teardown when `imported_to_gl` is
    /// set so late gfxstream blit fences attach before `AhbPoolReceiver::release_lease`.
    pub fn release(&self, handle: u32, release_fence: Option<OwnedFd>) -> bool {
        enum ReleaseAction<T: AhbTransport> {
            NotFound,
            Keep(Option<Arc<LeaseInner<T>>>),
            DropNow(Arc<LeaseInner<T>>),
            CloseGlThenDrop(Option<Arc<LeaseInner<T>>>),
        }

        let action = loop {
            let mut guard = self.inner.state.lock_unpoison();
            let Some(entry) = guard.entries.get_mut(&handle) else {
                break ReleaseAction::NotFound;
            };
            if entry.gl_teardown_in_progress {
                drop(self.inner.cv.wait_unpoison(guard));
                continue;
            }
            let fence_target = || release_fence.as_ref().map(|_| Arc::clone(&entry.active));
            if entry.refs == 0 {
                break ReleaseAction::Keep(fence_target());
            }
            if entry.refs > 1 {
                entry.refs -= 1;
                break ReleaseAction::Keep(fence_target());
            }
            if entry.imported_to_gl {
                entry.refs = 0;
                entry.imported_to_gl = false;
                entry.gl_teardown_in_progress = true;
                break ReleaseAction::CloseGlThenDrop(fence_target());
            }
            break guard
                .entries
                .remove(&handle)
                .map_or(ReleaseAction::NotFound, |e| {
                    ReleaseAction::DropNow(e.active)
                });
        };

        let attach_fence = |lease: Option<&Arc<LeaseInner<T>>>, fence: Option<OwnedFd>| {
            if let (Some(lease), Some(fence)) = (lease, fence) {
                lease.record_release_fence(fence);
            }
        };
        match action {
            ReleaseAction::NotFound => false,
            ReleaseAction::Keep(lease) => {
                attach_fence(lease.as_ref(), release_fence);
                true
            }
            ReleaseAction::DropNow(lease) => {
                attach_fence(Some(&lease), release_fence);
                drop(lease);
                true
            }
            ReleaseAction::CloseGlThenDrop(lease) => {
                attach_fence(lease.as_ref(), release_fence);
                (self.close_gl)(handle);
                let removed = {
                    let mut guard = self.inner.state.lock_unpoison();
                    let entry = guard.entries.remove(&handle);
                    self.inner.cv.notify_all();
                    entry
                };
                drop(removed);
                true
            }
        }
    }

    /// Resolves a live external handle for lazy gfxstream `EGLImage` import.
    /// Never blocks on GL teardown so gfxstream's `FrameBuffer` lock cannot deadlock.
    pub fn resolve_for_gfxstream(&self, handle: u32) -> Option<ResolvedGfxstreamAhb<T::Handle>> {
        let lease = self.begin_gfxstream_resolve(handle)?;
        Some((
            lease.handle.clone(),
            lease.dup_acquire_fence(),
            lease.width.max(1),
            lease.height.max(1),
            lease.fourcc,
        ))
    }

    fn begin_gfxstream_resolve(&self, handle: u32) -> Option<Arc<LeaseInner<T>>> {
        let mut guard = self.inner.state.lock_unpoison();
        let entry = guard.entries.get_mut(&handle)?;
        if entry.refs == 0 || entry.gl_teardown_in_progress {
            return None;
        }
        entry.imported_to_gl = true;
        Some(Arc::clone(&entry.active))
    }

    #[cfg(all(target_os = "android", feature = "android-graphics"))]
    fn abort_gfxstream_resolve(&self, handle: u32, lease: &Arc<LeaseInner<T>>) {
        let mut guard = self.inner.state.lock_unpoison();
        if let Some(entry) = guard.entries.get_mut(&handle)
            && !entry.gl_teardown_in_progress
            && Arc::ptr_eq(&entry.active, lease)
        {
            entry.imported_to_gl = false;
        }
    }

    #[cfg(any(test, all(target_os = "android", feature = "android-graphics")))]
    fn attach_gl_rgba_slot(
        &self,
        handle: u32,
        lease: &Arc<LeaseInner<T>>,
        slot: RgbaSlotLease<T::Handle>,
    ) -> Result<(), RgbaSlotLease<T::Handle>> {
        let mut guard = self.inner.state.lock_unpoison();
        let Some(entry) = guard.entries.get_mut(&handle) else {
            return Err(slot);
        };
        if entry.refs == 0 || entry.gl_teardown_in_progress || !Arc::ptr_eq(&entry.active, lease) {
            return Err(slot);
        }
        let prev = entry.gl_rgba_slot.replace(slot);
        drop(guard);
        drop(prev);
        Ok(())
    }

    /// Records a release fence for `handle`, including entries currently in two-phase GL teardown
    /// (`refs == 0`) so late GLES read fences from gfxstream attach before releasing either the
    /// pooled RGBA8 blit slot (for YUV handles) or the underlying external AHB lease (for direct
    /// RGB handles such as camera upright frames).
    pub fn record_release_fence(&self, handle: u32, fence: OwnedFd) {
        let target = {
            let guard = self.inner.state.lock_unpoison();
            guard.entries.get(&handle).map(|e| {
                if let Some(ref slot) = e.gl_rgba_slot {
                    Err(slot.fence_sink())
                } else {
                    Ok(Arc::clone(&e.active))
                }
            })
        };
        match target {
            Some(Ok(lease)) => lease.record_release_fence(fence),
            Some(Err(slot_sink)) => slot_sink.record_read_fence(fence),
            None => {}
        }
    }

    /// Acquires the current generation's handle, acquire fence, metadata, and RAII lease pin.
    pub fn acquire_lease_meta(&self, handle: u32) -> Option<AcquiredLease<T>> {
        let lease = self
            .inner
            .state
            .lock_unpoison()
            .entries
            .get(&handle)
            .filter(|e| e.refs > 0)
            .map(|e| Arc::clone(&e.active))?;
        Some(AcquiredLease {
            handle: lease.handle.clone(),
            acquire_fence: lease.dup_acquire_fence(),
            dataspace: lease.dataspace,
            crop: lease.crop,
            display_generation: lease.display_generation,
            pin: LeasePin(lease),
        })
    }

    fn wait_for_staged_frame(
        &self,
        key: LeaseKey,
        existing_handle: u32,
    ) -> Result<StagedLookup<T::Handle>, i32> {
        let deadline = Instant::now() + self.wait_timeout;
        loop {
            {
                let mut guard = self.inner.state.lock_unpoison();
                if existing_handle != 0
                    && let Some(entry) = guard.entries.get(&existing_handle)
                    && entry.refs > 0
                    && entry.active.matches_lease(key)
                {
                    return Ok(StagedLookup::AlreadyActive);
                }
                if let Some(staged) = guard.staged.remove(&key) {
                    return Ok(StagedLookup::Staged(staged.frame));
                }
            }
            if !self.receiver.has_peer(key.0) {
                return Err(libc::ENOENT);
            }
            let mut guard = self.inner.state.lock_unpoison();
            if let Some(staged) = guard.staged.remove(&key) {
                return Ok(StagedLookup::Staged(staged.frame));
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(libc::ETIMEDOUT);
            };
            let _ = self
                .inner
                .cv
                .wait_timeout_unpoison(guard, rem.min(FRAME_WAIT_POLL_STEP));
        }
    }

    fn build_lease(
        &self,
        req: KmsImportExternalAhbReq,
        frame: ReceivedAhbFrame<T::Handle>,
        extra_acquire_fence: Option<OwnedFd>,
    ) -> Result<Arc<LeaseInner<T>>, i32> {
        let width = if req.width > 0 {
            req.width
        } else {
            frame.buffer_meta.width.max(1)
        };
        let height = if req.height > 0 {
            req.height
        } else {
            frame.buffer_meta.height.max(1)
        };
        let fourcc = if req.fourcc != 0 {
            req.fourcc
        } else {
            ahb_format_to_drm_fourcc(frame.buffer_meta.format).map_err(|fmt| {
                log::warn!("import_external_ahb: unsupported AHB format 0x{fmt:x}");
                libc::EINVAL
            })?
        };
        let crop = if frame.crop[2] > frame.crop[0] && frame.crop[3] > frame.crop[1] {
            frame.crop
        } else {
            [0, 0, width as i32, height as i32]
        };
        Ok(Arc::new(LeaseInner {
            receiver: Arc::downgrade(&self.receiver),
            peer_channel_id: frame.peer_channel_id,
            pool_id: frame.pool_id,
            buf_id: frame.buf_id,
            lease_generation: frame.generation,
            display_generation: self.next_display_gen.fetch_add(1, Ordering::Relaxed),
            handle: frame.handle,
            width,
            height,
            fourcc,
            crop,
            dataspace: frame.dataspace,
            acquire_fence: merge_optional_fences(frame.acquire_fence, extra_acquire_fence),
            release_fence: Mutex::new(None),
        }))
    }

    fn update_existing_entry(
        &self,
        handle: u32,
        new_lease: Arc<LeaseInner<T>>,
    ) -> Result<u32, i32> {
        loop {
            let need_gl_close = {
                let mut guard = self.inner.state.lock_unpoison();
                let Some(entry) = guard.entries.get_mut(&handle).filter(|e| e.refs > 0) else {
                    return Err(libc::ENOENT);
                };
                if entry.gl_teardown_in_progress {
                    drop(self.inner.cv.wait_unpoison(guard));
                    continue;
                }
                if entry.imported_to_gl {
                    entry.imported_to_gl = false;
                    entry.gl_teardown_in_progress = true;
                    true
                } else {
                    let old_lease = std::mem::replace(&mut entry.active, new_lease);
                    drop(guard);
                    drop(old_lease);
                    return Ok(handle);
                }
            };
            if need_gl_close {
                (self.close_gl)(handle);
                let result = {
                    let mut guard = self.inner.state.lock_unpoison();
                    let res = match guard.entries.get_mut(&handle) {
                        Some(entry) => {
                            entry.gl_teardown_in_progress = false;
                            let old_slot = entry.gl_rgba_slot.take();
                            if entry.refs > 0 {
                                Ok((std::mem::replace(&mut entry.active, new_lease), old_slot))
                            } else {
                                drop(old_slot);
                                Err(libc::ENOENT)
                            }
                        }
                        None => Err(libc::ENOENT),
                    };
                    self.inner.cv.notify_all();
                    res
                };
                drop(result?);
                return Ok(handle);
            }
        }
    }
}

fn stage_received_frame<T: AhbTransport>(
    inner: &StoreInner<T>,
    frame: ReceivedAhbFrame<T::Handle>,
) {
    let key: LeaseKey = (
        frame.peer_channel_id,
        frame.pool_id,
        frame.buf_id,
        frame.generation,
    );
    let evicted = {
        let mut guard = inner.state.lock_unpoison();
        let mut dropped = None;
        if !guard.staged.contains_key(&key)
            && guard.staged.len() >= MAX_STAGED_FRAMES
            && let Some(oldest) = guard
                .staged
                .iter()
                .min_by_key(|(_, v)| v.seq)
                .map(|(&k, _)| k)
        {
            dropped = guard.staged.remove(&oldest).map(|s| s.frame);
        }
        guard.staged_seq = guard.staged_seq.wrapping_add(1);
        let seq = guard.staged_seq;
        let prev = guard
            .staged
            .insert(key, StagedFrame { seq, frame })
            .map(|s| s.frame);
        inner.cv.notify_all();
        (dropped, prev)
    };
    if let Some(receiver) = inner.receiver_weak.get().and_then(Weak::upgrade) {
        for stale in [evicted.0, evicted.1].into_iter().flatten() {
            let _ = receiver.release_lease(
                stale.peer_channel_id,
                stale.pool_id,
                stale.buf_id,
                stale.generation,
                None,
            );
        }
    }
}

fn alloc_external_id<T: AhbTransport>(state: &mut StoreState<T>) -> u32 {
    loop {
        let id = state.next_id;
        state.next_id = state.next_id.checked_add(1).unwrap_or(EXTERNAL_AHB_ID_BASE);
        if state.next_id < EXTERNAL_AHB_ID_BASE {
            state.next_id = EXTERNAL_AHB_ID_BASE;
        }
        if !state.entries.contains_key(&id) {
            return id;
        }
    }
}

#[cfg(all(target_os = "android", feature = "android-graphics"))]
#[path = "imported_ahb_android.rs"]
mod android_impl;

#[cfg(all(target_os = "android", feature = "android-graphics"))]
pub use android_impl::{AcquiredAndroidAhb, AndroidImportedAhbStore, ExternalLeasePin};
