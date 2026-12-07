//! Explicit synchronization via `wp_linux_drm_syncobj_v1` (v1) integrated into Smithay's
//! `add_pre_commit_hook` + `Blocker` + `Cacheable` transaction pipeline. Protocol `Dispatch2`
//! handlers live in `syncobj_dispatch.rs`.

use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use calloop::generic::Generic;
use calloop::{Interest, LoopHandle, Mode, PostAction, RegistrationToken};
use log::warn;
use smithay::wayland::compositor::{
    Blocker, BlockerState, BufferAssignment, Cacheable, CompositorHandler, SurfaceAttributes,
    add_blocker, with_states,
};
use wayland_protocols::wp::linux_drm_syncobj::v1::server::wp_linux_drm_syncobj_surface_v1::{
    self, WpLinuxDrmSyncobjSurfaceV1,
};
use wayland_server::{DisplayHandle, Resource, Weak, protocol::wl_surface::WlSurface};

use crate::syncobj_registry::{TimelineSyncobj, poll_fd_ready};

use super::dmabuf::DmabufBufferData;
use super::state::CompositorState;
use super::surface_state::PendingRelease;

/// One `(timeline, point)` pair attached to a surface commit as acquire or release sync.
#[derive(Clone)]
pub struct SyncPoint {
    pub timeline: Arc<TimelineSyncobj>,
    pub point: u64,
}

impl SyncPoint {
    pub fn signal_immediate(&self) {
        self.timeline.signal_point(self.point, None);
    }

    pub fn signal_with_fence(&self, fence: Option<OwnedFd>) {
        self.timeline.signal_point(self.point, fence);
    }
}

type SyncWaiterSlot = Arc<Mutex<Option<(Arc<TimelineSyncobj>, u64)>>>;

/// Message delivered from Kumquat's GPU thread to the `calloop` Wayland thread when a
/// previously-unmaterialized timeline acquire point becomes available.
pub struct SyncWakeMsg {
    pub surface: Weak<WlSurface>,
    pub ready: Arc<AtomicBool>,
    pub waiter: SyncWaiterSlot,
    pub sync_fd_slot: Arc<Mutex<Option<OwnedFd>>>,
    pub acquire: SyncPoint,
    pub fence_fd: Option<OwnedFd>,
}

/// Double-buffered explicit synchronization state stored in Smithay's `MultiCache`.
#[derive(Default)]
pub struct SyncobjCachedState {
    pub acquire_point: Option<SyncPoint>,
    pub release_point: Option<SyncPoint>,
    pub acquired_sync_fd: Option<Arc<Mutex<Option<OwnedFd>>>>,
}

impl Cacheable for SyncobjCachedState {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        Self {
            acquire_point: self.acquire_point.take(),
            release_point: self.release_point.take(),
            acquired_sync_fd: self.acquired_sync_fd.take(),
        }
    }

    fn merge_into(mut self, into: &mut Self, _dh: &DisplayHandle) {
        if self.acquire_point.is_some() || self.release_point.is_some() {
            into.acquire_point = self.acquire_point.take();
            if let Some(old_rel) = into.release_point.take() {
                old_rel.signal_immediate();
            }
            into.release_point = self.release_point.take();
            into.acquired_sync_fd = self.acquired_sync_fd.take();
        }
    }
}

impl Drop for SyncobjCachedState {
    fn drop(&mut self) {
        if let Some(rp) = self.release_point.take() {
            rp.signal_immediate();
        }
    }
}

/// Smithay `Blocker` that holds a surface transaction until the commit's acquire point is ready.
struct SyncobjBlocker {
    ready: Arc<AtomicBool>,
    waiter: SyncWaiterSlot,
}

impl Blocker for SyncobjBlocker {
    fn state(&self) -> BlockerState {
        if self.ready.load(Ordering::Acquire) {
            BlockerState::Released
        } else {
            BlockerState::Pending
        }
    }
}

impl Drop for SyncobjBlocker {
    fn drop(&mut self) {
        if let Some((tl, waiter_id)) = self.waiter.lock().unwrap().take() {
            tl.cancel_waiter(waiter_id);
        }
    }
}

/// Per-surface syncobj binding and active calloop acquire-eventfd registration tokens.
#[derive(Default)]
pub(super) struct SyncobjSurfaceData {
    pub(super) resource: Option<Weak<WpLinuxDrmSyncobjSurfaceV1>>,
    pub(super) pending_tokens: Vec<RegistrationToken>,
}

/// Marker stored in `SurfaceData::data_map` to enforce single `wp_linux_drm_syncobj_surface_v1`
/// per surface, install the pre-commit hook once, and detach pending eventfd tokens on destroy.
pub(super) struct SyncobjSurfaceMarker(pub(super) Mutex<SyncobjSurfaceData>);

/// Signals explicit release sync point and/or releases `wl_buffer`, deferring via `calloop`
/// until `fence` becomes readable when a display release fence is still unsignaled.
pub fn dispatch_buffer_release(
    loop_handle: &LoopHandle<'static, CompositorState>,
    rel: PendingRelease,
    fence: Option<OwnedFd>,
) {
    let Some(fd) = fence.filter(|f| !poll_fd_ready(f.as_fd())) else {
        rel.send_with_fence(None);
        return;
    };
    if let Some(rp) = rel.release_point {
        let watch_fd = fd.try_clone().ok();
        rp.signal_with_fence(Some(fd));
        if let Some(wfd) = watch_fd {
            let watch_rp = rp.clone();
            let source = Generic::new(wfd, Interest::READ, Mode::OneShot);
            if loop_handle
                .insert_source(source, move |_readiness, _fd, _state| {
                    watch_rp.timeline.mark_point_signaled(watch_rp.point);
                    Ok(PostAction::Remove)
                })
                .is_err()
            {
                rp.timeline.mark_point_signaled(rp.point);
            }
        } else {
            rp.timeline.mark_point_signaled(rp.point);
        }
        if rel.buffer.is_alive() {
            rel.buffer.release();
        }
        return;
    }
    let wl_buf = rel.buffer;
    let cb_buf = wl_buf.clone();
    let source = Generic::new(fd, Interest::READ, Mode::OneShot);
    if loop_handle
        .insert_source(source, move |_readiness, _fd, _state| {
            if cb_buf.is_alive() {
                cb_buf.release();
            }
            Ok(PostAction::Remove)
        })
        .is_err()
        && wl_buf.is_alive()
    {
        wl_buf.release();
    }
}

/// Signals any unconsumed release points and removes pending acquire-eventfd calloop sources
/// registered for a dying surface so unsignaled eventfds never leak across client teardown.
pub fn clear_surface_syncobj(state: &mut CompositorState, surface: &WlSurface) {
    let tokens = with_states(surface, |states| {
        if states.cached_state.has::<SyncobjCachedState>() {
            let mut guard = states.cached_state.get::<SyncobjCachedState>();
            if let Some(rp) = guard.pending().release_point.take() {
                rp.signal_immediate();
            }
            if let Some(rp) = guard.current().release_point.take() {
                rp.signal_immediate();
            }
        }
        states
            .data_map
            .get::<SyncobjSurfaceMarker>()
            .map(|m| std::mem::take(&mut m.0.lock().unwrap().pending_tokens))
            .unwrap_or_default()
    });
    for token in tokens {
        state.loop_handle.remove(token);
    }
}

/// Handles a `SyncWakeMsg` sent from Kumquat when an acquire timeline point materializes.
pub fn on_sync_point_materialized(state: &mut CompositorState, msg: SyncWakeMsg) {
    // Waiter already fired; prevent `SyncobjBlocker::drop` from calling `cancel_waiter`.
    let _ = msg.waiter.lock().unwrap().take();
    match msg.fence_fd {
        None => release_sync_blocker(state, &msg.surface, &msg.ready),
        Some(fd) => {
            if is_sync_file_fd(fd.as_fd()) {
                *msg.sync_fd_slot.lock().unwrap() = Some(fd);
                release_sync_blocker(state, &msg.surface, &msg.ready);
            } else {
                arm_acquire_eventfd(state, msg.surface, fd, msg.acquire, msg.ready);
            }
        }
    }
}

fn release_sync_blocker(
    state: &mut CompositorState,
    weak_surface: &Weak<WlSurface>,
    ready: &AtomicBool,
) {
    ready.store(true, Ordering::Release);
    if let Ok(surface) = weak_surface.upgrade()
        && let Some(client) = surface.client()
    {
        let dh = state.dh.clone();
        state
            .client_compositor_state(&client)
            .blocker_cleared(state, &dh);
    }
}

fn arm_acquire_eventfd(
    state: &mut CompositorState,
    weak_surface: Weak<WlSurface>,
    fd: OwnedFd,
    acquire: SyncPoint,
    ready: Arc<AtomicBool>,
) {
    let source = Generic::new(fd, Interest::READ, Mode::OneShot);
    let weak_cb = weak_surface.clone();
    let ready_cb = Arc::clone(&ready);
    let token_slot: Arc<Mutex<Option<RegistrationToken>>> = Arc::new(Mutex::new(None));
    let token_cb = Arc::clone(&token_slot);
    let res = state
        .loop_handle
        .insert_source(source, move |_readiness, _fd, comp_state| {
            // CRITICAL: NEVER `read()` the fence fd — guest `hostFence` shares this eventfd
            // and checks its counter in `isSignaled()`. Simply dropping the `OwnedFd` via
            // `PostAction::Remove` releases our dup cleanly.
            if let Some(tok) = token_cb.lock().unwrap().take()
                && let Ok(surf) = weak_cb.upgrade()
            {
                with_states(&surf, |states| {
                    if let Some(marker) = states.data_map.get::<SyncobjSurfaceMarker>() {
                        marker
                            .0
                            .lock()
                            .unwrap()
                            .pending_tokens
                            .retain(|t| *t != tok);
                    }
                });
            }
            acquire.timeline.mark_point_signaled(acquire.point);
            release_sync_blocker(comp_state, &weak_cb, &ready_cb);
            Ok(PostAction::Remove)
        });
    match res {
        Ok(token) => {
            *token_slot.lock().unwrap() = Some(token);
            if let Ok(surf) = weak_surface.upgrade() {
                with_states(&surf, |states| {
                    if let Some(marker) = states.data_map.get::<SyncobjSurfaceMarker>() {
                        marker.0.lock().unwrap().pending_tokens.push(token);
                    }
                });
            }
        }
        Err(err) => {
            warn!("failed to arm syncobj acquire fence on calloop: {err}");
            release_sync_blocker(state, &weak_surface, &ready);
        }
    }
}

type SyncobjValidationErr = (
    WpLinuxDrmSyncobjSurfaceV1,
    wp_linux_drm_syncobj_surface_v1::Error,
    &'static str,
);

fn clear_syncobj_err(
    pending: &mut SyncobjCachedState,
    sync_obj: WpLinuxDrmSyncobjSurfaceV1,
    code: wp_linux_drm_syncobj_surface_v1::Error,
    msg: &'static str,
) -> Result<Option<SyncPoint>, SyncobjValidationErr> {
    pending.acquire_point = None;
    pending.release_point = None;
    Err((sync_obj, code, msg))
}

fn validate_syncobj_commit(surface: &WlSurface) -> Result<Option<SyncPoint>, SyncobjValidationErr> {
    with_states(surface, |states| {
        let sync_obj = states
            .data_map
            .get::<SyncobjSurfaceMarker>()
            .and_then(|m| {
                m.0.lock()
                    .unwrap()
                    .resource
                    .as_ref()
                    .and_then(|w| w.upgrade().ok())
            })
            .filter(Resource::is_alive);
        let Some(sync_obj) = sync_obj else {
            return Ok(None);
        };
        let attached_buf = match &states
            .cached_state
            .get::<SurfaceAttributes>()
            .pending()
            .buffer
        {
            Some(BufferAssignment::NewBuffer(buf)) => Some(buf.clone()),
            _ => None,
        };
        let mut sync_guard = states.cached_state.get::<SyncobjCachedState>();
        let pending = sync_guard.pending();
        let Some(buf) = attached_buf else {
            return if pending.acquire_point.is_some() || pending.release_point.is_some() {
                clear_syncobj_err(
                    pending,
                    sync_obj,
                    wp_linux_drm_syncobj_surface_v1::Error::NoBuffer,
                    "syncobj acquire/release point set without attaching a non-null buffer",
                )
            } else {
                Ok(None)
            };
        };
        if buf.data::<DmabufBufferData>().is_none() {
            return clear_syncobj_err(
                pending,
                sync_obj,
                wp_linux_drm_syncobj_surface_v1::Error::UnsupportedBuffer,
                "wp_linux_drm_syncobj_v1 requires a linux-dmabuf buffer",
            );
        }
        let Some(acq) = pending.acquire_point.clone() else {
            return clear_syncobj_err(
                pending,
                sync_obj,
                wp_linux_drm_syncobj_surface_v1::Error::NoAcquirePoint,
                "buffer committed with wp_linux_drm_syncobj_surface_v1 without acquire point",
            );
        };
        let Some(rel) = pending.release_point.as_ref() else {
            return clear_syncobj_err(
                pending,
                sync_obj,
                wp_linux_drm_syncobj_surface_v1::Error::NoReleasePoint,
                "buffer committed with wp_linux_drm_syncobj_surface_v1 without release point",
            );
        };
        if acq.timeline.id() == rel.timeline.id() && acq.point >= rel.point {
            return clear_syncobj_err(
                pending,
                sync_obj,
                wp_linux_drm_syncobj_surface_v1::Error::ConflictingPoints,
                "acquire point must be strictly less than release point on the same timeline",
            );
        }
        Ok(Some(acq))
    })
}

pub(super) fn syncobj_pre_commit_hook(
    state: &mut CompositorState,
    _dh: &DisplayHandle,
    surface: &WlSurface,
) {
    let acq = match validate_syncobj_commit(surface) {
        Ok(Some(acq)) => acq,
        Ok(None) => return,
        Err((sync_obj, code, msg)) => {
            sync_obj.post_error(code, msg);
            return;
        }
    };

    arm_or_attach_acquire_point(state, surface, acq);
}

fn arm_or_attach_acquire_point(state: &mut CompositorState, surface: &WlSurface, acq: SyncPoint) {
    let ready = Arc::new(AtomicBool::new(false));
    let waiter_slot: SyncWaiterSlot = Arc::new(Mutex::new(None));
    let sync_fd_slot: Arc<Mutex<Option<OwnedFd>>> = Arc::new(Mutex::new(None));

    let sync_wake_tx = state.sync_wake_tx.clone();
    let weak_cb = surface.downgrade();
    let ready_cb = Arc::clone(&ready);
    let waiter_cb = Arc::clone(&waiter_slot);
    let slot_cb = Arc::clone(&sync_fd_slot);
    let acq_cb = acq.clone();

    match acq.timeline.take_or_subscribe_point(acq.point, move |fd| {
        let _ = sync_wake_tx.send(SyncWakeMsg {
            surface: weak_cb,
            ready: ready_cb,
            waiter: waiter_cb,
            sync_fd_slot: slot_cb,
            acquire: acq_cb,
            fence_fd: fd,
        });
    }) {
        Ok(None) => {}
        Ok(Some(fd)) => {
            if is_sync_file_fd(fd.as_fd()) {
                *sync_fd_slot.lock().unwrap() = Some(fd);
                with_states(surface, |states| {
                    states
                        .cached_state
                        .get::<SyncobjCachedState>()
                        .pending()
                        .acquired_sync_fd = Some(sync_fd_slot);
                });
            } else {
                add_blocker(
                    surface,
                    SyncobjBlocker {
                        ready: Arc::clone(&ready),
                        waiter: waiter_slot,
                    },
                );
                arm_acquire_eventfd(state, surface.downgrade(), fd, acq, ready);
            }
        }
        Err(waiter_id) => {
            *waiter_slot.lock().unwrap() = Some((Arc::clone(&acq.timeline), waiter_id));
            with_states(surface, |states| {
                states
                    .cached_state
                    .get::<SyncobjCachedState>()
                    .pending()
                    .acquired_sync_fd = Some(sync_fd_slot);
            });
            add_blocker(
                surface,
                SyncobjBlocker {
                    ready,
                    waiter: waiter_slot,
                },
            );
        }
    }
}

/// Returns `true` iff `fd` is a real Linux kernel `sync_file` FD (verified via
/// `SYNC_IOC_FILE_INFO`), which can be passed straight to `ASurfaceTransaction_setBuffer` or
/// `eglCreateSyncKHR(EGL_SYNC_NATIVE_FENCE_ANDROID)` without waiting on the CPU.
fn is_sync_file_fd(fd: BorrowedFd<'_>) -> bool {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        // _IOWR('>', 4, struct sync_file_info) — struct sync_file_info is 56 bytes on 64-bit Linux.
        const SYNC_IOC_FILE_INFO: libc::Ioctl = 0xC038_3E04u32 as libc::Ioctl;
        #[repr(C)]
        struct SyncFileInfo {
            name: [u8; 32],
            status: i32,
            flags: u32,
            num_fences: u32,
            pad: u32,
            sync_fence_info: u64,
        }
        let mut info = SyncFileInfo {
            name: [0; 32],
            status: 0,
            flags: 0,
            num_fences: 0,
            pad: 0,
            sync_fence_info: 0,
        };
        // SAFETY: `fd` is a valid open descriptor and `info` matches Linux `struct sync_file_info`.
        unsafe { libc::ioctl(fd.as_raw_fd(), SYNC_IOC_FILE_INFO, &mut info) == 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let _ = fd;
        false
    }
}
