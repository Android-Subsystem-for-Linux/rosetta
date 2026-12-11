//! Shared host DRM syncobj timeline registry bridging `KumquatServer` (Sentry `virtgpu`
//! `drm_syncobj` ioctls) and `WaylandServer` (`wp_linux_drm_syncobj_v1`).
//!
//! Each `TimelineSyncobj` owns:
//! - A 4 KiB shared `memfd` (`carrier_fd`) registered by `(st_dev, st_ino)` for O(1) lookup when
//!   Wayland clients pass a `drm_syncobj` FD to `wp_linux_drm_syncobj_manager_v1.import_timeline`.
//!   Its first 16 bytes store lock-free atomic `(materialized_point, signaled_point)` counters
//!   mapped by both Host `DisplayRole` and Sentry `virtgpu` (never mappable by guest userspace),
//!   allowing zero-IPC `DRM_IOCTL_SYNCOBJ_QUERY` and fast-path `TIMELINE_WAIT`.
//! - A `notify` descriptor (`eventfd` on Linux/Android) signaled whenever a point is materialized,
//!   signaled, or reset so Sentry wakes waiting guest tasks via `fdnotifier` without polling.
//! - Per-point host fence FDs (`eventfd` or native Android `sync_file`) and out-of-order
//!   materialization waiters required by `wp_linux_drm_syncobj_v1`.

use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rustix::io::fcntl_dupfd_cloexec;

use crate::gpu_registry::fd_identity;

const SHARED_PAGE_SIZE: usize = 4096;

#[repr(C)]
struct SharedSyncPage {
    materialized_point: AtomicU64,
    signaled_point: AtomicU64,
}

type MaterializeCallback = Box<dyn FnOnce(Option<OwnedFd>) + Send>;

struct TimelineWaiter {
    waiter_id: u64,
    point: u64,
    on_materialized: MaterializeCallback,
}

struct TimelineInner {
    points: BTreeMap<u64, Option<OwnedFd>>,
    waiters: Vec<TimelineWaiter>,
    next_waiter_id: u64,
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
            // SAFETY: Standard Linux/Android `eventfd` syscall with CLOEXEC|NONBLOCK.
            let raw = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            if raw < 0 {
                return Err(format!(
                    "eventfd failed: {}",
                    std::io::Error::last_os_error()
                ));
            }
            // SAFETY: `raw` is a newly created eventfd owned by us.
            let write_fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let peer_fd = dup_cloexec(write_fd.as_fd())?;
            Ok((Self { write_fd }, peer_fd))
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let mut fds = [-1 as libc::c_int; 2];
            // SAFETY: `fds` is a valid 2-element array for `pipe`.
            if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                return Err(format!("pipe failed: {}", std::io::Error::last_os_error()));
            }
            for fd in fds {
                // SAFETY: Both descriptors are newly created by `pipe`.
                unsafe {
                    let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                    let flags = libc::fcntl(fd, libc::F_GETFL);
                    if flags >= 0 {
                        let _ = libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                    }
                }
            }
            // SAFETY: Both descriptors are newly created by `pipe`.
            let read_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
            // SAFETY: Both descriptors are newly created by `pipe`.
            let write_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };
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
            let val: u64 = 1;
            // SAFETY: Writing an 8-byte counter increment to a live non-blocking eventfd.
            let _ = unsafe {
                libc::write(
                    self.write_fd.as_raw_fd(),
                    (&val as *const u64).cast::<libc::c_void>(),
                    std::mem::size_of::<u64>(),
                )
            };
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let byte: u8 = 1;
            // SAFETY: Writing 1 byte to a live non-blocking pipe write end.
            let _ = unsafe {
                libc::write(
                    self.write_fd.as_raw_fd(),
                    (&byte as *const u8).cast::<libc::c_void>(),
                    1,
                )
            };
            let _ = &self.read_fd;
        }
    }
}

/// One timeline-capable DRM syncobj shared between Sentry `virtgpu` and host `WaylandServer`.
pub struct TimelineSyncobj {
    id: u32,
    page: NonNull<SharedSyncPage>,
    _carrier_fd: OwnedFd,
    notify: NotifyChannel,
    inner: Mutex<TimelineInner>,
}

// SAFETY: `page` points to a fixed 4 KiB `MAP_SHARED` mapping accessed exclusively through
// `AtomicU64` fields and unmapped only in `Drop` when no references remain.
unsafe impl Send for TimelineSyncobj {}
// SAFETY: All interior state is synchronized via `AtomicU64` or `Mutex<TimelineInner>`.
unsafe impl Sync for TimelineSyncobj {}

impl Drop for TimelineSyncobj {
    fn drop(&mut self) {
        // SAFETY: `self.page` was returned by `mmap(NULL, SHARED_PAGE_SIZE, ...)` in `new`.
        unsafe {
            let _ = libc::munmap(self.page.as_ptr().cast::<libc::c_void>(), SHARED_PAGE_SIZE);
        }
    }
}

impl TimelineSyncobj {
    fn new(id: u32, initial_signaled: bool) -> Result<(Self, OwnedFd, OwnedFd), String> {
        let carrier_fd = create_shared_sync_memfd()?;
        // SAFETY: `carrier_fd` is a valid 4 KiB shared memory file descriptor.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SHARED_PAGE_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                carrier_fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED || ptr.is_null() {
            return Err(format!(
                "mmap syncobj page failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let page = NonNull::new(ptr.cast::<SharedSyncPage>())
            .ok_or_else(|| "mmap syncobj page returned null".to_string())?;
        let init_val = u64::from(initial_signaled);
        // SAFETY: The newly mapped 4 KiB page is zero-initialized, page-aligned, and exclusively
        // accessed through atomic loads/stores of `SharedSyncPage`.
        unsafe {
            page.as_ref()
                .materialized_point
                .store(init_val, Ordering::Release);
            page.as_ref()
                .signaled_point
                .store(init_val, Ordering::Release);
        }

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
            inner: Mutex::new(TimelineInner {
                points,
                waiters: Vec::new(),
                next_waiter_id: 1,
            }),
        };
        Ok((syncobj, carrier_peer_fd, notify_peer_fd))
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    fn page(&self) -> &SharedSyncPage {
        // SAFETY: `self.page` remains mapped for the entire lifetime of `self`.
        unsafe { self.page.as_ref() }
    }

    pub fn materialized_point(&self) -> u64 {
        self.page().materialized_point.load(Ordering::Acquire)
    }

    pub fn signaled_point(&self) -> u64 {
        self.page().signaled_point.load(Ordering::Acquire)
    }

    /// Resets a binary syncobj back to unsignaled (`DRM_IOCTL_SYNCOBJ_RESET`).
    pub fn reset(&self) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
    /// completion. Any waiting Wayland surface commits whose required point is now satisfied are
    /// dispatched outside the internal mutex.
    pub fn signal_point(&self, point: u64, fence_fd: Option<OwnedFd>) {
        let fence_fd = match fence_fd {
            Some(fd) if poll_fd_ready(fd.as_fd()) => None,
            other => other,
        };

        let ready_callbacks: Vec<(MaterializeCallback, Option<OwnedFd>)> = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let effective_point = if point == 0 { 1 } else { point };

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

            let mut ready = Vec::new();
            let waiters = std::mem::take(&mut guard.waiters);
            let mut remaining = Vec::with_capacity(waiters.len());
            for waiter in waiters {
                if waiter.point <= effective_point {
                    let fd = find_point_fd_locked(&guard, waiter.point);
                    ready.push((waiter.on_materialized, fd));
                } else {
                    remaining.push(waiter);
                }
            }
            guard.waiters = remaining;
            ready
        };

        self.notify.wake();
        for (cb, fd) in ready_callbacks {
            cb(fd);
        }
    }

    /// Records that a host fence previously returned for `point` has become readable (`POLLIN`),
    /// advancing the shared-page `signaled_point` and waking Sentry waiters.
    pub fn mark_point_signaled(&self, point: u64) {
        let changed = {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if point == 0 {
                if let Some(entry) = guard.points.get_mut(&0) {
                    *entry = None;
                }
                let prev = self.page().signaled_point.swap(1, Ordering::Release);
                prev == 0
            } else {
                if let Some(entry) = guard.points.get_mut(&point) {
                    *entry = None;
                }
                let prev = self.page().signaled_point.load(Ordering::Acquire);
                self.recompute_signaled_locked(&mut guard);
                self.page().signaled_point.load(Ordering::Acquire) > prev
            }
        };
        if changed {
            self.notify.wake();
        }
    }

    /// Queries whether `point` is already materialized/signaled, or subscribes `on_materialized`
    /// to fire once `signal_point(p >= point, ...)` arrives (supporting `wp_linux_drm_syncobj_v1`
    /// out-of-order commits where `wl_surface.commit` arrives before GPU submission).
    ///
    /// Returns:
    /// - `Ok(None)`: `point` is already signaled (zero-syscall fast path).
    /// - `Ok(Some(fd))`: `point` is materialized with an in-flight host fence FD to wait on.
    /// - `Err(waiter_id)`: `point` is not yet materialized; `on_materialized` will be invoked
    ///   when it arrives (or can be cancelled with `cancel_waiter(waiter_id)`).
    pub fn take_or_subscribe_point(
        &self,
        point: u64,
        on_materialized: impl FnOnce(Option<OwnedFd>) + Send + 'static,
    ) -> Result<Option<OwnedFd>, u64> {
        if self.signaled_point() >= point {
            return Ok(None);
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.recompute_signaled_locked(&mut guard);
        if self.signaled_point() >= point {
            return Ok(None);
        }
        if let Some((&k, entry)) = guard.points.range(point..).next() {
            match entry {
                None => {
                    self.page().signaled_point.fetch_max(k, Ordering::Release);
                    return Ok(None);
                }
                Some(fd) => {
                    if poll_fd_ready(fd.as_fd()) {
                        if let Some(slot) = guard.points.get_mut(&k) {
                            *slot = None;
                        }
                        self.recompute_signaled_locked(&mut guard);
                        return Ok(None);
                    }
                    if let Ok(duped) = dup_cloexec(fd.as_fd()) {
                        return Ok(Some(duped));
                    }
                    return Ok(None);
                }
            }
        }
        let waiter_id = guard.next_waiter_id;
        guard.next_waiter_id += 1;
        guard.waiters.push(TimelineWaiter {
            waiter_id,
            point,
            on_materialized: Box::new(on_materialized),
        });
        Err(waiter_id)
    }

    pub fn cancel_waiter(&self, waiter_id: u64) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.waiters.retain(|w| w.waiter_id != waiter_id);
    }

    /// Exports a duplicated host fence FD for `point` (`Ok(None)` if already signaled, `Err` if
    /// the requested point has not yet been materialized).
    pub fn export_point_fd(&self, point: u64) -> Result<Option<OwnedFd>, String> {
        if point > 0 && self.signaled_point() >= point {
            return Ok(None);
        }
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        self.recompute_signaled_locked(&mut guard);
        if self.signaled_point() >= point {
            return Ok(None);
        }
        let Some((&k, entry)) = guard.points.range(point..).next() else {
            return Err(format!("timeline point {point} not materialized"));
        };
        match entry {
            None => {
                self.page().signaled_point.fetch_max(k, Ordering::Release);
                Ok(None)
            }
            Some(fd) => {
                if poll_fd_ready(fd.as_fd()) {
                    if let Some(slot) = guard.points.get_mut(&k) {
                        *slot = None;
                    }
                    self.recompute_signaled_locked(&mut guard);
                    Ok(None)
                } else {
                    dup_cloexec(fd.as_fd()).map(Some)
                }
            }
        }
    }

    fn recompute_signaled_locked(&self, guard: &mut TimelineInner) {
        let mut max_signaled = self.page().signaled_point.load(Ordering::Acquire);
        let mut newly_signaled_keys = Vec::new();
        for (&k, entry) in &guard.points {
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
                        newly_signaled_keys.push(k);
                        if k > max_signaled {
                            max_signaled = k;
                        }
                    } else {
                        break;
                    }
                }
            }
        }
        for k in newly_signaled_keys {
            if let Some(slot) = guard.points.get_mut(&k) {
                *slot = None;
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

fn find_point_fd_locked(guard: &TimelineInner, point: u64) -> Option<OwnedFd> {
    if point == 0 {
        return guard
            .points
            .get(&0)
            .and_then(|opt| opt.as_ref())
            .filter(|fd| !poll_fd_ready(fd.as_fd()))
            .and_then(|fd| dup_cloexec(fd.as_fd()).ok());
    }
    guard
        .points
        .range(point..)
        .next()
        .and_then(|(_, opt)| opt.as_ref())
        .filter(|fd| !poll_fd_ready(fd.as_fd()))
        .and_then(|fd| dup_cloexec(fd.as_fd()).ok())
}

/// Thread-safe registry mapping syncobj IDs and carrier memfd `(st_dev, st_ino)` identities to
/// shared `TimelineSyncobj` instances inside one `DisplayRole` process.
pub struct SyncobjRegistry {
    next_id: AtomicU32,
    inner: RwLock<RegistryInner>,
}

#[derive(Default)]
struct RegistryInner {
    by_id: HashMap<u32, (Arc<TimelineSyncobj>, (u64, u64))>,
    by_inode: HashMap<(u64, u64), Arc<TimelineSyncobj>>,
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
            inner: RwLock::new(RegistryInner::default()),
        }
    }

    /// Creates a new `TimelineSyncobj`, registers its `carrier_fd` inode and `id`, and returns
    /// `(syncobj_id, carrier_fd_dup, notify_fd_dup)` to pass over Kumquat IPC.
    pub fn create(&self, initial_signaled: bool) -> Result<(u32, OwnedFd, OwnedFd), String> {
        let id = loop {
            let candidate = self.next_id.fetch_add(1, Ordering::Relaxed);
            if candidate != 0 {
                break candidate;
            }
        };
        let (syncobj, carrier_peer, notify_peer) = TimelineSyncobj::new(id, initial_signaled)?;
        let key = fd_identity(carrier_peer.as_fd())?;
        let arc = Arc::new(syncobj);
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.by_id.insert(id, (Arc::clone(&arc), key));
        guard.by_inode.insert(key, arc);
        Ok((id, carrier_peer, notify_peer))
    }

    pub fn lookup_id(&self, id: u32) -> Option<Arc<TimelineSyncobj>> {
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_id
            .get(&id)
            .map(|(arc, _)| Arc::clone(arc))
    }

    pub fn lookup_fd(&self, fd: BorrowedFd<'_>) -> Option<Arc<TimelineSyncobj>> {
        let key = fd_identity(fd).ok()?;
        self.inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .by_inode
            .get(&key)
            .map(Arc::clone)
    }

    pub fn remove(&self, id: u32) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, key)) = guard.by_id.remove(&id) {
            guard.by_inode.remove(&key);
        }
    }
}

pub fn poll_fd_ready(fd: BorrowedFd<'_>) -> bool {
    let mut pfd = libc::pollfd {
        fd: fd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` is a valid stack `pollfd` referencing a live descriptor.
        let rc = unsafe { libc::poll(&mut pfd, 1, 0) };
        if rc < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            }
            return false;
        }
        return rc > 0 && (pfd.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP)) != 0;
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
            "rosetta_syncobj",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .map_err(|e| format!("memfd_create(rosetta_syncobj): {e}"))?;
        ftruncate(&fd, SHARED_PAGE_SIZE as u64)
            .map_err(|e| format!("ftruncate(rosetta_syncobj): {e}"))?;
        let _ = fcntl_add_seals(&fd, SealFlags::SHRINK | SealFlags::GROW | SealFlags::SEAL);
        Ok(fd)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("rosetta-syncobj-{}-{seq}.tmp", std::process::id()));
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
