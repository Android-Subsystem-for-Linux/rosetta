//! Shared host DRM syncobj timeline registry serving `KumquatServer` (Sentry `virtgpu`
//! `drm_syncobj` ioctls).
//!
//! Each `TimelineSyncobj` owns:
//! - A 4 KiB shared `memfd` (`carrier_fd`) whose first 16 bytes store lock-free atomic
//!   `(materialized_point, signaled_point)` counters mapped by both Host `GraphicsRole` and
//!   Sentry `virtgpu` (never mappable by guest userspace), allowing zero-IPC
//!   `DRM_IOCTL_SYNCOBJ_QUERY` and fast-path `TIMELINE_WAIT`.
//! - A `notify` descriptor (`eventfd` on Linux/Android) signaled whenever a point is materialized,
//!   signaled, or reset so Sentry wakes waiting guest tasks via `fdnotifier` without polling.
//! - Per-point host fence FDs (`eventfd` or native Android `sync_file`).

use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rustix::io::fcntl_dupfd_cloexec;
use rustix::mm::ProtFlags;

pub use crate::kms::fence::poll_fd_ready;
use crate::util::{MutexUnpoisonExt, RwLockUnpoisonExt};
use asl_media::mmap::RawMmap;

const SHARED_PAGE_SIZE: usize = 4096;

#[repr(C)]
struct SharedSyncPage {
    materialized_point: AtomicU64,
    signaled_point: AtomicU64,
}

struct TimelineInner {
    points: BTreeMap<u64, Option<OwnedFd>>,
}

struct NotifyChannel {
    write_fd: OwnedFd,
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    read_fd: Mutex<Option<OwnedFd>>,
}

impl NotifyChannel {
    fn new() -> Result<(Self, OwnedFd), String> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use rustix::event::{EventfdFlags, eventfd};
            let write_fd = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)
                .map_err(|e| format!("eventfd failed: {e}"))?;
            let peer_fd = dup_cloexec(write_fd.as_fd())?;
            Ok((Self { write_fd }, peer_fd))
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
            use rustix::io::ioctl_fioclex;
            use rustix::pipe::pipe;

            let (read_fd, write_fd) = pipe().map_err(|e| format!("pipe failed: {e}"))?;
            for fd in [&read_fd, &write_fd] {
                let _ = ioctl_fioclex(fd);
                if let Ok(flags) = fcntl_getfl(fd) {
                    let _ = fcntl_setfl(fd, flags | OFlags::NONBLOCK);
                }
            }
            let peer_fd = dup_cloexec(read_fd.as_fd())?;
            Ok((
                Self {
                    write_fd,
                    read_fd: Mutex::new(Some(read_fd)),
                },
                peer_fd,
            ))
        }
    }

    fn wake(&self) {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            let _ = rustix::io::write(&self.write_fd, &1u64.to_ne_bytes());
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = rustix::io::write(&self.write_fd, &[1u8]);
            let _ = &self.read_fd;
        }
    }
}

struct MappedSyncPage(RawMmap);

impl MappedSyncPage {
    fn map(fd: BorrowedFd<'_>) -> Result<Self, String> {
        // SAFETY: `fd` is a valid 4 KiB shared memory file descriptor.
        let mmap = unsafe {
            RawMmap::map_shared(fd, SHARED_PAGE_SIZE, ProtFlags::READ | ProtFlags::WRITE)
        }
        .map_err(|e| format!("mmap syncobj page ({SHARED_PAGE_SIZE} bytes) failed: {e}"))?;
        Ok(Self(mmap))
    }

    fn as_ref(&self) -> &SharedSyncPage {
        // SAFETY: `self.0` remains mapped for 4 KiB (`>= size_of::<SharedSyncPage>()`) for the
        // entire lifetime of `self`, page-aligned and accessed exclusively through `AtomicU64`.
        unsafe { &*self.0.as_ptr().cast::<SharedSyncPage>() }
    }
}

/// One timeline-capable DRM syncobj shared between Sentry `virtgpu` and host `KumquatServer`.
pub struct TimelineSyncobj {
    id: u32,
    page: MappedSyncPage,
    _carrier_fd: OwnedFd,
    notify: NotifyChannel,
    inner: Mutex<TimelineInner>,
}

impl TimelineSyncobj {
    fn new(id: u32, initial_signaled: bool) -> Result<(Self, OwnedFd, OwnedFd), String> {
        let carrier_fd = create_shared_sync_memfd()?;
        let page = MappedSyncPage::map(carrier_fd.as_fd())?;
        let init_val = u64::from(initial_signaled);
        let shared = page.as_ref();
        shared.materialized_point.store(init_val, Ordering::Release);
        shared.signaled_point.store(init_val, Ordering::Release);

        let (notify, notify_peer_fd) = NotifyChannel::new()?;
        let carrier_peer_fd = dup_cloexec(carrier_fd.as_fd())?;
        let mut points = BTreeMap::new();
        if initial_signaled {
            points.insert(0, None);
        }
        let syncobj = Self {
            id,
            page,
            _carrier_fd: carrier_fd,
            notify,
            inner: Mutex::new(TimelineInner { points }),
        };
        Ok((syncobj, carrier_peer_fd, notify_peer_fd))
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    fn page(&self) -> &SharedSyncPage {
        self.page.as_ref()
    }

    pub fn materialized_point(&self) -> u64 {
        self.page().materialized_point.load(Ordering::Acquire)
    }

    pub fn signaled_point(&self) -> u64 {
        self.page().signaled_point.load(Ordering::Acquire)
    }

    /// Resets a binary syncobj back to unsignaled (`DRM_IOCTL_SYNCOBJ_RESET`).
    pub fn reset(&self) {
        let mut guard = self.inner.lock_unpoison();
        guard.points.clear();
        self.page().materialized_point.store(0, Ordering::Release);
        self.page().signaled_point.store(0, Ordering::Release);
        drop(guard);
        self.notify.wake();
    }

    /// Materializes and optionally signals `point` (`0` = binary syncobj, `> 0` = timeline point).
    ///
    /// Passing `fence_fd = None` marks the point immediately signaled; passing `Some(fd)` attaches
    /// a host pollable fence (`eventfd` or Android `sync_file`) that becomes `POLLIN` on GPU
    /// completion.
    pub fn signal_point(&self, point: u64, fence_fd: Option<OwnedFd>) {
        let fence_fd = match fence_fd {
            Some(fd) if poll_fd_ready(fd.as_fd()) => None,
            other => other,
        };

        {
            let mut guard = self.inner.lock_unpoison();
            if point == 0 {
                guard.points.clear();
                let is_signaled = fence_fd.is_none();
                guard.points.insert(0, fence_fd);
                self.page().materialized_point.store(1, Ordering::Release);
                self.page()
                    .signaled_point
                    .store(u64::from(is_signaled), Ordering::Release);
            } else {
                guard.points.insert(point, fence_fd);
                self.page()
                    .materialized_point
                    .fetch_max(point, Ordering::Release);
                self.recompute_signaled_locked(&mut guard);
            }
        }

        self.notify.wake();
    }

    /// Exports a duplicated host fence FD for `point` (`Ok(None)` if already signaled, `Err` if
    /// the requested point has not yet been materialized).
    pub fn export_point_fd(&self, point: u64) -> Result<Option<OwnedFd>, String> {
        if point > 0 && self.signaled_point() >= point {
            return Ok(None);
        }
        let mut guard = self.inner.lock_unpoison();
        if point == 0 {
            let Some(entry) = guard.points.get_mut(&0) else {
                return Err("binary syncobj has no fence".into());
            };
            return match entry {
                None => Ok(None),
                Some(fd) if poll_fd_ready(fd.as_fd()) => {
                    *entry = None;
                    self.page().signaled_point.store(1, Ordering::Release);
                    Ok(None)
                }
                Some(fd) => dup_cloexec(fd.as_fd()).map(Some),
            };
        }
        self.query_timeline_point_locked(&mut guard, point)
            .unwrap_or_else(|| Err(format!("timeline point {point} not materialized")))
    }

    /// Queries materialized timeline state for `point` while holding `guard`.
    /// Returns `None` when `point` is not yet materialized.
    fn query_timeline_point_locked(
        &self,
        guard: &mut TimelineInner,
        point: u64,
    ) -> Option<Result<Option<OwnedFd>, String>> {
        self.recompute_signaled_locked(guard);
        if self.signaled_point() >= point {
            return Some(Ok(None));
        }
        let (&target_k, _) = guard.points.range(point..).next()?;
        // Timeline monotonicity: `point` must not be reported signaled while any earlier
        // materialized point `<= target_k` is still unsignaled.
        let mut unsignaled: Vec<OwnedFd> = Vec::new();
        for (&_k, entry) in guard.points.range_mut(1..=target_k) {
            if let Some(fd) = entry {
                if poll_fd_ready(fd.as_fd()) {
                    *entry = None;
                } else {
                    match dup_cloexec(fd.as_fd()) {
                        Ok(dup_fd) => unsignaled.push(dup_fd),
                        Err(err) => return Some(Err(err)),
                    }
                }
            }
        }
        if unsignaled.is_empty() {
            self.recompute_signaled_locked(guard);
            return Some(Ok(None));
        }
        if unsignaled.len() == 1 {
            return Some(Ok(unsignaled.pop()));
        }
        // Merge all unsignaled kernel `sync_file` fences in `1..=target_k` when supported so a
        // single wait enforces timeline monotonicity; fall back to the earliest unsignaled FD
        // (e.g. non-`sync_file` test pipes) if `SYNC_IOC_MERGE` is unavailable.
        let earliest = match dup_cloexec(unsignaled[0].as_fd()) {
            Ok(fd) => fd,
            Err(err) => return Some(Err(err)),
        };
        match asl_media::sync_fence::merge_fences(unsignaled) {
            Ok(Some(merged)) => Some(Ok(Some(merged))),
            Ok(None) => {
                self.recompute_signaled_locked(guard);
                Some(Ok(None))
            }
            Err(_) => Some(Ok(Some(earliest))),
        }
    }

    fn recompute_signaled_locked(&self, guard: &mut TimelineInner) {
        let mut max_signaled = self.page().signaled_point.load(Ordering::Acquire);
        for (&k, entry) in &mut guard.points {
            if k == 0 {
                continue;
            }
            match entry {
                None => {
                    if k > max_signaled {
                        max_signaled = k;
                    }
                }
                Some(fd) => {
                    if poll_fd_ready(fd.as_fd()) {
                        *entry = None;
                        if k > max_signaled {
                            max_signaled = k;
                        }
                    } else {
                        break;
                    }
                }
            }
        }
        if max_signaled > 0 {
            self.page()
                .signaled_point
                .fetch_max(max_signaled, Ordering::Release);
            // Prune signaled history strictly covered by `signaled_point`.
            guard
                .points
                .retain(|&k, v| k == 0 || k > max_signaled || v.is_some());
        }
    }
}

/// Thread-safe registry mapping syncobj IDs to shared `TimelineSyncobj` instances inside one
/// `GraphicsRole` process.
pub struct SyncobjRegistry {
    next_id: AtomicU32,
    by_id: RwLock<HashMap<u32, Arc<TimelineSyncobj>>>,
}

impl Default for SyncobjRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SyncobjRegistry {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU32::new(1),
            by_id: RwLock::new(HashMap::new()),
        }
    }

    /// Creates a new `TimelineSyncobj`, registers it by `id`, and returns
    /// `(syncobj_id, carrier_fd_dup, notify_fd_dup)` to pass over Kumquat IPC.
    pub fn create(&self, initial_signaled: bool) -> Result<(u32, OwnedFd, OwnedFd), String> {
        let id = loop {
            let candidate = self.next_id.fetch_add(1, Ordering::Relaxed);
            if candidate != 0 {
                break candidate;
            }
        };
        let (syncobj, carrier_peer, notify_peer) = TimelineSyncobj::new(id, initial_signaled)?;
        self.by_id.write_unpoison().insert(id, Arc::new(syncobj));
        Ok((id, carrier_peer, notify_peer))
    }

    pub fn lookup_id(&self, id: u32) -> Option<Arc<TimelineSyncobj>> {
        self.by_id.read_unpoison().get(&id).map(Arc::clone)
    }

    pub fn remove(&self, id: u32) {
        self.by_id.write_unpoison().remove(&id);
    }
}

fn dup_cloexec(fd: BorrowedFd<'_>) -> Result<OwnedFd, String> {
    fcntl_dupfd_cloexec(fd, 0).map_err(|e| format!("fcntl_dupfd_cloexec: {e}"))
}

fn create_shared_sync_memfd() -> Result<OwnedFd, String> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use rustix::fs::{MemfdFlags, SealFlags, fcntl_add_seals, ftruncate, memfd_create};
        let fd = memfd_create(
            "asl_syncobj",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .map_err(|e| format!("memfd_create(asl_syncobj): {e}"))?;
        ftruncate(&fd, SHARED_PAGE_SIZE as u64)
            .map_err(|e| format!("ftruncate(asl_syncobj): {e}"))?;
        let _ = fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL);
        Ok(fd)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("asl-syncobj-{}-{seq}.tmp", std::process::id()));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("create temp syncobj memfd: {e}"))?;
        let _ = std::fs::remove_file(&path);
        file.set_len(SHARED_PAGE_SIZE as u64)
            .map_err(|e| format!("set_len temp syncobj memfd: {e}"))?;
        Ok(file.into())
    }
}

#[cfg(test)]
#[path = "syncobj_registry_tests.rs"]
mod tests;
