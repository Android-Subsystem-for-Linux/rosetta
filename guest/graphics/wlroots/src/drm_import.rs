//! Virtual DRM render-node PRIME dma-buf import (`cb_handle` lookup) and implicit fence polling.

use std::os::fd::RawFd;

// Standard Linux aarch64/x86_64 DRM / virtio-gpu ioctl commands.
const DRM_IOCTL_GEM_CLOSE: libc::c_ulong = 0x4008_6409;
const DRM_IOCTL_PRIME_FD_TO_HANDLE: libc::c_ulong = 0xc00c_642e;
const DRM_IOCTL_VIRTGPU_RESOURCE_INFO: libc::c_ulong = 0xc010_6445;

const DMABUF_FENCE_TIMEOUT_MS: libc::c_int = 100;

#[repr(C)]
struct DrmGemClose {
    handle: u32,
    pad: u32,
}

#[repr(C)]
struct DrmPrimeHandle {
    handle: u32,
    flags: u32,
    fd: i32,
}

#[repr(C)]
struct DrmVirtgpuResourceInfo {
    bo_handle: u32,
    res_handle: u32,
    size: u32,
    blob_mem: u32,
}

/// Opens `/dev/dri/renderD128` for compositor PRIME handle import and `wlr_linux_dmabuf_v1`
/// feedback (`main_device`). Returns `-1` on failure.
pub(crate) fn open_render_node() -> RawFd {
    // SAFETY: static NUL-terminated path passed to libc::open with O_RDWR | O_CLOEXEC.
    unsafe {
        libc::open(
            c"/dev/dri/renderD128".as_ptr(),
            libc::O_RDWR | libc::O_CLOEXEC,
        )
    }
}

/// Resolves a guest PRIME dma-buf FD to the underlying host gfxstream ColorBuffer handle
/// (`res_handle`) via `PRIME_FD_TO_HANDLE` -> `VIRTGPU_RESOURCE_INFO` -> `GEM_CLOSE`.
pub(crate) fn import_dmabuf_cb_handle(drm_fd: RawFd, dmabuf_fd: RawFd) -> Option<u32> {
    if drm_fd < 0 || dmabuf_fd < 0 {
        return None;
    }
    let mut prime = DrmPrimeHandle {
        handle: 0,
        flags: 0,
        fd: dmabuf_fd,
    };
    // SAFETY: `drm_fd` and `dmabuf_fd` are open FDs; `prime` matches Linux `struct drm_prime_handle`.
    if unsafe { libc::ioctl(drm_fd, DRM_IOCTL_PRIME_FD_TO_HANDLE as _, &raw mut prime) } < 0 {
        return None;
    }
    let mut info = DrmVirtgpuResourceInfo {
        bo_handle: prime.handle,
        res_handle: 0,
        size: 0,
        blob_mem: 0,
    };
    // SAFETY: `info` matches Linux `struct drm_virtgpu_resource_info` for `prime.handle`.
    let info_ok =
        unsafe { libc::ioctl(drm_fd, DRM_IOCTL_VIRTGPU_RESOURCE_INFO as _, &raw mut info) } == 0;
    let mut close = DrmGemClose {
        handle: prime.handle,
        pad: 0,
    };
    // SAFETY: releases the temporary GEM handle acquired by `DRM_IOCTL_PRIME_FD_TO_HANDLE`.
    unsafe {
        libc::ioctl(drm_fd, DRM_IOCTL_GEM_CLOSE as _, &raw mut close);
    }
    if !info_ok || info.res_handle == 0 {
        return None;
    }
    Some(info.res_handle)
}

/// Waits for any write fence attached to `dmabuf_fd` via `DMA_BUF_IOCTL_IMPORT_SYNC_FILE` to
/// signal (`POLLIN`), bounded by `DMABUF_FENCE_TIMEOUT_MS` so a stalled client cannot wedge the
/// compositor.
pub(crate) fn wait_dmabuf_fence(dmabuf_fd: RawFd) {
    if dmabuf_fd < 0 {
        return;
    }
    let mut pfd = libc::pollfd {
        fd: dmabuf_fd,
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        // SAFETY: `pfd` points to a valid single-element `pollfd` array.
        let ret = unsafe { libc::poll(&raw mut pfd, 1, DMABUF_FENCE_TIMEOUT_MS) };
        if ret < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        break;
    }
}
