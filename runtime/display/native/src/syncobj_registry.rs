//! Shared host DRM syncobj timeline registry serving `KumquatServer` (Sentry `virtgpu`
//! `drm_syncobj` ioctls).
//!
//! Each `TimelineSyncobj` owns:
//! - A 4 KiB shared `memfd` (`carrier_fd`) whose first 16 bytes store lock-free atomic
//!   `(materialized_point, signaled_point)` counters mapped by both Host `DisplayRole` and
//!   Sentry `virtgpu` (never mappable by guest userspace), allowing zero-IPC
//!   `DRM_IOCTL_SYNCOBJ_QUERY` and fast-path `TIMELINE_WAIT`.
//! - A `notify` descriptor (`eventfd` on Linux/Android) signaled whenever a point is materialized,
//!   signaled, or reset so Sentry wakes waiting guest tasks via `fdnotifier` without polling.
//! - Per-point host fence FDs (`eventfd` or native Android `sync_file`).

use std::collections::{BTreeMap, HashMap};
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use std::os::fd::FromRawFd;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::fcntl_dupfd_cloexec;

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
            let _ = rustix::io::write(&self.write_fd, &1u64.to_ne_bytes());
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            let _ = rustix::io::write(&self.write_fd, &[1u8]);
            let _ = &self.read_fd;
        }
    }
}

struct MappedSyncPage(NonNull<SharedSyncPage>);

// SAFETY: Points to a fixed 4 KiB `MAP_SHARED` mapping accessed exclusively through `AtomicU64`
// fields and unmapped only in `Drop` when no references remain.
unsafe impl Send for MappedSyncPage {}
// SAFETY: All interior accesses through `as_ref` use `AtomicU64`.
unsafe impl Sync for MappedSyncPage {}

impl MappedSyncPage {
    fn map(fd: BorrowedFd<'_>) -> Result<Self, String> {
        // SAFETY: `fd` is a valid 4 KiB shared memory file descriptor.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SHARED_PAGE_SIZE,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(format!(
                "mmap syncobj page failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        let page = NonNull::new(ptr.cast::<SharedSyncPage>())
            .ok_or_else(|| "mmap syncobj page returned null".to_string())?;
        Ok(Self(page))
    }

    fn as_ref(&self) -> &SharedSyncPage {
        // SAFETY: `self.0` remains mapped for the entire lifetime of `self`.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for MappedSyncPage {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `mmap(NULL, SHARED_PAGE_SIZE, ...)` in `map`.
        let _ = unsafe { libc::munmap(self.0.as_ptr().cast(), SHARED_PAGE_SIZE) };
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
    /// completion.
    pub fn signal_point(&self, point: u64, fence_fd: Option<OwnedFd>) {
        let fence_fd = match fence_fd {
            Some(fd) if poll_fd_ready(fd.as_fd()) => None,
            other => other,
        };

        {
            let mut guard = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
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
        let (_k, entry) = guard.points.range_mut(point..).next()?;
        match entry {
            None => Some(Ok(None)),
            Some(fd) => {
                if poll_fd_ready(fd.as_fd()) {
                    *entry = None;
                    self.recompute_signaled_locked(guard);
                    Some(Ok(None))
                } else {
                    Some(dup_cloexec(fd.as_fd()).map(Some))
                }
            }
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
/// `DisplayRole` process.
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
        self.by_id
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, Arc::new(syncobj));
        Ok((id, carrier_peer, notify_peer))
    }

    pub fn lookup_id(&self, id: u32) -> Option<Arc<TimelineSyncobj>> {
        self.by_id
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&id)
            .map(Arc::clone)
    }

    pub fn remove(&self, id: u32) {
        self.by_id
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }
}

pub fn poll_fd_ready(fd: BorrowedFd<'_>) -> bool {
    let mut pfds = [PollFd::new(&fd, PollFlags::IN)];
    let zero = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    loop {
        match poll(&mut pfds, Some(&zero)) {
            Ok(n) => {
                return n > 0
                    && pfds[0]
                        .revents()
                        .intersects(PollFlags::IN | PollFlags::ERR | PollFlags::HUP);
            }
            Err(rustix::io::Errno::INTR) => {}
            Err(_) => return false,
        }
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
