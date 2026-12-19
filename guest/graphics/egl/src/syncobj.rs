//! Linux DRM timeline syncobj helpers and per-slot `wp_linux_drm_syncobj_v1` state for
//! `libasl.graphics.egl.so`'s Wayland presentation path.
use super::wayland_client::{WaylandClient, WlArgument};
use asl_drm_uapi::{ioctl_retry, sys};
use rustix::fs::{Mode, OFlags, open};
use std::{
    error::Error,
    ffi::c_void,
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    ptr,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn create_handle(drm_fd: BorrowedFd<'_>) -> io::Result<u32> {
    let mut arg = sys::drm_syncobj_create::default();
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    unsafe { ioctl_retry(drm_fd, sys::ASL_DRM_IOCTL_SYNCOBJ_CREATE, &mut arg, false) }?;
    Ok(arg.handle)
}

fn destroy_handle(drm_fd: BorrowedFd<'_>, handle: u32) {
    if handle == 0 {
        return;
    }
    let mut arg = sys::drm_syncobj_destroy { handle, pad: 0 };
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    let _ = unsafe { ioctl_retry(drm_fd, sys::ASL_DRM_IOCTL_SYNCOBJ_DESTROY, &mut arg, false) };
}

fn handle_to_fd(drm_fd: BorrowedFd<'_>, handle: u32) -> io::Result<OwnedFd> {
    let mut arg = sys::drm_syncobj_handle {
        handle,
        flags: 0,
        fd: -1,
        pad: 0,
    };
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    unsafe {
        ioctl_retry(
            drm_fd,
            sys::ASL_DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD,
            &mut arg,
            false,
        )
    }?;
    // SAFETY: `DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD` returns a new owned guest FD.
    Ok(unsafe { OwnedFd::from_raw_fd(arg.fd) })
}

fn import_sync_file(
    drm_fd: BorrowedFd<'_>,
    handle: u32,
    sync_fd: BorrowedFd<'_>,
) -> io::Result<()> {
    let mut arg = sys::drm_syncobj_handle {
        handle,
        flags: sys::DRM_SYNCOBJ_FD_TO_HANDLE_FLAGS_IMPORT_SYNC_FILE,
        fd: sync_fd.as_raw_fd(),
        pad: 0,
    };
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    unsafe {
        ioctl_retry(
            drm_fd,
            sys::ASL_DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE,
            &mut arg,
            false,
        )
    }
}

fn transfer(
    drm_fd: BorrowedFd<'_>,
    src_handle: u32,
    src_point: u64,
    dst_handle: u32,
    dst_point: u64,
) -> io::Result<()> {
    let mut arg = sys::drm_syncobj_transfer {
        src_handle,
        dst_handle,
        src_point,
        dst_point,
        flags: 0,
        pad: 0,
    };
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    unsafe { ioctl_retry(drm_fd, sys::ASL_DRM_IOCTL_SYNCOBJ_TRANSFER, &mut arg, false) }
}

fn timeline_signal(drm_fd: BorrowedFd<'_>, handle: u32, point: u64) -> io::Result<()> {
    let handles = [handle];
    let points = [point];
    let mut arg = sys::drm_syncobj_timeline_array {
        handles: handles.as_ptr() as u64,
        points: points.as_ptr() as u64,
        count_handles: 1,
        flags: 0,
    };
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    unsafe {
        ioctl_retry(
            drm_fd,
            sys::ASL_DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL,
            &mut arg,
            false,
        )
    }
}

pub(super) fn timeline_wait(
    drm_fd: BorrowedFd<'_>,
    handles: &[u32],
    points: &[u64],
    timeout_nsec: i64,
) -> io::Result<Option<usize>> {
    let mut arg = sys::drm_syncobj_timeline_wait {
        handles: handles.as_ptr() as u64,
        points: points.as_ptr() as u64,
        timeout_nsec,
        count_handles: handles.len() as u32,
        flags: sys::DRM_SYNCOBJ_WAIT_FLAGS_WAIT_FOR_SUBMIT,
        first_signaled: 0,
        pad: 0,
        deadline_nsec: 0,
    };
    // SAFETY: `drm_fd` is a live DRM render node descriptor and `arg` matches Linux DRM UAPI.
    match unsafe {
        ioctl_retry(
            drm_fd,
            sys::ASL_DRM_IOCTL_SYNCOBJ_TIMELINE_WAIT,
            &mut arg,
            false,
        )
    } {
        Ok(()) => Ok(Some(arg.first_signaled as usize)),
        Err(err) if err.raw_os_error() == Some(libc::ETIME) => Ok(None),
        Err(err) => Err(err),
    }
}

pub(super) struct SlotSync {
    pub acquire_handle: u32,
    pub release_handle: u32,
    pub wl_acquire_timeline: *mut c_void,
    pub wl_release_timeline: *mut c_void,
    pub acquire_point: u64,
    pub release_point: u64,
    pub pending_release: bool,
}

pub(super) struct SurfaceSync {
    client: &'static WaylandClient,
    manager: *mut c_void,
    surface_sync: *mut c_void,
    drm_fd: OwnedFd,
    tmp_bin_handle: u32,
}

impl SurfaceSync {
    pub fn try_new(
        client: &'static WaylandClient,
        manager: *mut c_void,
        surface_wrapper: *mut c_void,
    ) -> Option<Self> {
        if manager.is_null() {
            return None;
        }
        let drm_fd = open(
            c"/dev/dri/renderD128",
            OFlags::RDWR | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .ok()?;
        let tmp_bin_handle = create_handle(drm_fd.as_fd()).ok()?;
        let mut args = [
            WlArgument { o: ptr::null_mut() },
            WlArgument { o: surface_wrapper },
        ];
        // SAFETY: wp_linux_drm_syncobj_manager_v1::get_surface is opcode 1 ("no").
        let surface_sync = unsafe {
            (client.proxy_marshal_array_constructor_versioned)(
                manager,
                1,
                args.as_mut_ptr(),
                &*client.syncobj_surface_interface,
                1,
            )
        };
        if surface_sync.is_null() {
            destroy_handle(drm_fd.as_fd(), tmp_bin_handle);
            return None;
        }
        Some(Self {
            client,
            manager,
            surface_sync,
            drm_fd,
            tmp_bin_handle,
        })
    }

    pub fn drm_fd(&self) -> BorrowedFd<'_> {
        self.drm_fd.as_fd()
    }

    pub fn create_slot(&self) -> Result<SlotSync> {
        let fd = self.drm_fd.as_fd();
        let acquire_handle =
            create_handle(fd).map_err(|e| format!("DRM_IOCTL_SYNCOBJ_CREATE acquire: {e}"))?;
        let release_handle = match create_handle(fd) {
            Ok(h) => h,
            Err(e) => {
                destroy_handle(fd, acquire_handle);
                return Err(format!("DRM_IOCTL_SYNCOBJ_CREATE release: {e}").into());
            }
        };
        let acq_fd = match handle_to_fd(fd, acquire_handle) {
            Ok(f) => f,
            Err(e) => {
                destroy_handle(fd, acquire_handle);
                destroy_handle(fd, release_handle);
                return Err(format!("DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD acquire: {e}").into());
            }
        };
        let rel_fd = match handle_to_fd(fd, release_handle) {
            Ok(f) => f,
            Err(e) => {
                destroy_handle(fd, acquire_handle);
                destroy_handle(fd, release_handle);
                return Err(format!("DRM_IOCTL_SYNCOBJ_HANDLE_TO_FD release: {e}").into());
            }
        };
        let wl_acquire_timeline = self.import_timeline(acq_fd.as_raw_fd());
        let wl_release_timeline = self.import_timeline(rel_fd.as_raw_fd());
        if wl_acquire_timeline.is_null() || wl_release_timeline.is_null() {
            self.destroy_timeline(wl_acquire_timeline);
            self.destroy_timeline(wl_release_timeline);
            destroy_handle(fd, acquire_handle);
            destroy_handle(fd, release_handle);
            return Err("wp_linux_drm_syncobj_manager_v1::import_timeline failed".into());
        }
        Ok(SlotSync {
            acquire_handle,
            release_handle,
            wl_acquire_timeline,
            wl_release_timeline,
            acquire_point: 0,
            release_point: 0,
            pending_release: false,
        })
    }

    pub fn destroy_slot(&self, slot: &SlotSync) {
        self.destroy_timeline(slot.wl_acquire_timeline);
        self.destroy_timeline(slot.wl_release_timeline);
        let fd = self.drm_fd.as_fd();
        destroy_handle(fd, slot.acquire_handle);
        destroy_handle(fd, slot.release_handle);
    }

    pub fn submit_slot(&self, slot: &mut SlotSync, fence: Option<OwnedFd>) -> Result<()> {
        let fd = self.drm_fd.as_fd();
        slot.acquire_point += 1;
        slot.release_point += 1;
        if let Some(fence_fd) = fence {
            import_sync_file(fd, self.tmp_bin_handle, fence_fd.as_fd())
                .map_err(|e| format!("DRM_IOCTL_SYNCOBJ_FD_TO_HANDLE(IMPORT_SYNC_FILE): {e}"))?;
            transfer(
                fd,
                self.tmp_bin_handle,
                0,
                slot.acquire_handle,
                slot.acquire_point,
            )
            .map_err(|e| format!("DRM_IOCTL_SYNCOBJ_TRANSFER acquire: {e}"))?;
        } else {
            timeline_signal(fd, slot.acquire_handle, slot.acquire_point)
                .map_err(|e| format!("DRM_IOCTL_SYNCOBJ_TIMELINE_SIGNAL acquire: {e}"))?;
        }
        let mut acq_args = [
            WlArgument {
                o: slot.wl_acquire_timeline,
            },
            WlArgument {
                u: (slot.acquire_point >> 32) as u32,
            },
            WlArgument {
                u: slot.acquire_point as u32,
            },
        ];
        let mut rel_args = [
            WlArgument {
                o: slot.wl_release_timeline,
            },
            WlArgument {
                u: (slot.release_point >> 32) as u32,
            },
            WlArgument {
                u: slot.release_point as u32,
            },
        ];
        // SAFETY: wp_linux_drm_syncobj_surface_v1::set_acquire_point (opcode 1) and
        // set_release_point (opcode 2), both taking ("ouu").
        unsafe {
            (self.client.proxy_marshal_array)(self.surface_sync, 1, acq_args.as_mut_ptr());
            (self.client.proxy_marshal_array)(self.surface_sync, 2, rel_args.as_mut_ptr());
        }
        slot.pending_release = true;
        Ok(())
    }

    fn import_timeline(&self, raw_fd: i32) -> *mut c_void {
        let mut args = [WlArgument { o: ptr::null_mut() }, WlArgument { h: raw_fd }];
        // SAFETY: wp_linux_drm_syncobj_manager_v1::import_timeline is opcode 2 ("nh");
        // libwayland-client dups `raw_fd` before returning.
        unsafe {
            (self.client.proxy_marshal_array_constructor_versioned)(
                self.manager,
                2,
                args.as_mut_ptr(),
                &*self.client.syncobj_timeline_interface,
                1,
            )
        }
    }

    fn destroy_timeline(&self, timeline: *mut c_void) {
        if timeline.is_null() {
            return;
        }
        // SAFETY: wp_linux_drm_syncobj_timeline_v1::destroy is opcode 0 ("").
        unsafe {
            (self.client.proxy_marshal_array)(timeline, 0, ptr::null_mut());
            (self.client.proxy_destroy)(timeline);
        }
    }
}

impl Drop for SurfaceSync {
    fn drop(&mut self) {
        destroy_handle(self.drm_fd.as_fd(), self.tmp_bin_handle);
        // SAFETY: Destroying our live wp_linux_drm_syncobj_surface_v1 proxy before Display's queue.
        unsafe {
            (self.client.proxy_marshal_array)(self.surface_sync, 0, ptr::null_mut());
            (self.client.proxy_destroy)(self.surface_sync);
        }
    }
}
