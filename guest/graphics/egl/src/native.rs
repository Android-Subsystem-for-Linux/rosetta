use crate::bridge::{ffi, sys};
use cxx::{SharedPtr, UniquePtr};
use std::{
    io,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    pin::Pin,
    ptr::{self, NonNull},
};

const DMA_BUF_SYNC_WRITE: u32 = 2;
// _IOW('b', 3, struct dma_buf_import_sync_file) on Linux aarch64/x86_64.
const DMA_BUF_IOCTL_IMPORT_SYNC_FILE: libc::c_ulong = 0x4008_6203;

#[repr(C)]
struct DmaBufImportSyncFile {
    flags: u32,
    fd: i32,
}

pub(super) struct Window {
    device: UniquePtr<ffi::VirtGpuDevice>,
    native: NonNull<ffi::EmulatedANativeWindow>,
}

impl Window {
    pub fn new(width: u16, height: u16) -> Result<Self, String> {
        Self::new_with_format(width, height, sys::ASL_AHB_RGBA)
    }

    pub fn new_with_format(width: u16, height: u16, ahb_format: u32) -> Result<Self, String> {
        let device = ffi::create_device(sys::VirtGpuCapset::kCapsetNone, -1);
        if device.is_null() {
            return Err("gfxstream could not open the virtio GPU device".into());
        }
        // SAFETY: the upstream platform factory returns a newly allocated device to its caller.
        let device = unsafe { UniquePtr::from_raw(device) };
        let native = NonNull::new(ffi::new_window(width.into(), height.into(), ahb_format))
            .ok_or("could not allocate a gfxstream native window")?;
        Ok(Self { device, native })
    }

    fn native(&mut self) -> Pin<&mut ffi::EmulatedANativeWindow> {
        // SAFETY: our reference retains this allocation. The EGL window lock
        // serializes native queue operations and no Rust reference crosses a swap.
        unsafe { Pin::new_unchecked(self.native.as_mut()) }
    }

    pub fn handle(&mut self) -> usize {
        self.native().handle()
    }

    pub fn allocate(&mut self, size: (u16, u16), linear: bool) -> Result<Buffer, String> {
        let (w, h) = (u32::from(size.0), u32::from(size.1));
        let stride = w * 4;
        let bytes = stride
            .checked_mul(h)
            .ok_or_else(|| format!("virtio color buffer {w}x{h} exceeds 4 GiB"))?;
        let mut flags = sys::VIRGL_BIND_RENDER_TARGET | sys::VIRGL_BIND_SHARED;
        if linear {
            flags |= sys::VIRGL_BIND_LINEAR;
        }
        let mut resource = self.device.pin_mut().create_resource(
            w,
            h,
            stride,
            bytes,
            sys::ASL_VIRGL_RGBA,
            sys::PIPE_TEXTURE_2D,
            flags,
        );
        if resource.is_null() {
            return Err(format!("gfxstream could not allocate color buffer {w}x{h}"));
        }
        // SAFETY: no second owner exists yet and the device has returned the resource.
        let result = unsafe { resource.pin_mut_unchecked() }.wait();
        if result != 0 {
            return Err(format!("waiting for color buffer {w}x{h} failed: {result}"));
        }
        // SAFETY: resource still has a single owner before new_buffer clones it.
        let raw_fd = ffi::export_dmabuf(unsafe { resource.pin_mut_unchecked() });
        if raw_fd < 0 {
            return Err(format!(
                "exporting PRIME dma-buf for color buffer {w}x{h} failed"
            ));
        }
        // SAFETY: export_dmabuf returns a newly created PRIME dma-buf FD owned by the caller.
        let dmabuf_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let native = ffi::new_buffer(w, h, sys::ASL_DRM_RGBA, resource.clone());
        Ok(Buffer {
            _resource: resource,
            native,
            dmabuf_fd,
            drm_format: sys::ASL_DRM_RGBA,
            linear,
        })
    }

    pub fn import_fd(
        &mut self,
        width: u32,
        height: u32,
        drm_format: u32,
        fd: OwnedFd,
    ) -> Result<Buffer, String> {
        let ahb_drm = match drm_format {
            sys::ASL_DRM_RGBA | sys::ASL_DRM_XBGR => sys::ASL_DRM_RGBA,
            sys::ASL_DRM_BGRA | sys::ASL_DRM_XRGB => sys::ASL_DRM_BGRA,
            sys::ASL_DRM_ABGR2101010 | sys::ASL_DRM_XBGR2101010 => sys::ASL_DRM_ABGR2101010,
            sys::ASL_DRM_ABGR16161616F => sys::ASL_DRM_ABGR16161616F,
            other => {
                return Err(format!("unsupported GBM surface DRM fourcc 0x{other:08x}"));
            }
        };
        // DrmVirtGpuDevice::importBlob closes handle.osHandle; duplicate first so Buffer retains its FD.
        // SAFETY: `fd` is a valid owned PRIME dma-buf descriptor.
        let dup_fd = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup_fd < 0 {
            return Err("fcntl(F_DUPFD_CLOEXEC) failed for GBM buffer".into());
        }
        let resource = ffi::import_dmabuf(self.device.pin_mut(), dup_fd);
        if resource.is_null() {
            return Err(format!(
                "importing GBM PRIME dma-buf {width}x{height} failed"
            ));
        }
        let native = ffi::new_buffer(width, height, ahb_drm, resource.clone());
        Ok(Buffer {
            _resource: resource,
            native,
            dmabuf_fd: fd,
            drm_format: ahb_drm,
            linear: false,
        })
    }

    pub fn queue(&mut self, buffer: &mut Buffer) {
        let handle = buffer.native.pin_mut().handle();
        // SAFETY: the slot retains the buffer until the guest dequeues it or the surface is destroyed.
        unsafe { self.native().queue(handle, -1) };
    }

    pub fn take(&mut self, submitted: &mut Buffer) -> Result<Option<OwnedFd>, String> {
        let mut handle = ptr::null_mut();
        let mut fd = -1;
        // SAFETY: a successful EGL swap enqueued the submitted buffer; both outputs are writable.
        let result = unsafe { self.native().dequeue(&mut handle, &mut fd) };
        // SAFETY: dequeue transfers ownership of any supplied sync descriptor.
        let fence = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) });
        if result != 0 || handle != submitted.native.pin_mut().handle() {
            return Err(format!(
                "gfxstream returned an unexpected presentation buffer ({result})"
            ));
        }
        Ok(fence)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // EGL owns its own native window reference while the surface exists.
        self.native().release();
    }
}

pub(super) struct Buffer {
    _resource: SharedPtr<ffi::VirtGpuResource>,
    native: UniquePtr<ffi::EmulatedAHardwareBuffer>,
    dmabuf_fd: OwnedFd,
    drm_format: u32,
    linear: bool,
}

impl Buffer {
    pub fn dmabuf_fd(&self) -> BorrowedFd<'_> {
        self.dmabuf_fd.as_fd()
    }

    pub fn drm_format(&self) -> u32 {
        self.drm_format
    }

    pub fn is_linear(&self) -> bool {
        self.linear
    }

    pub fn import_write_sync_file(&self, fence: BorrowedFd<'_>) -> Result<(), String> {
        let mut import = DmaBufImportSyncFile {
            flags: DMA_BUF_SYNC_WRITE,
            fd: fence.as_raw_fd(),
        };
        // SAFETY: `self.dmabuf_fd` is a live PRIME dma-buf FD and `import` matches Linux's
        // `dma_buf_import_sync_file` ABI for `DMA_BUF_IOCTL_IMPORT_SYNC_FILE`.
        let ret = unsafe {
            libc::ioctl(
                self.dmabuf_fd.as_raw_fd(),
                DMA_BUF_IOCTL_IMPORT_SYNC_FILE as _,
                &raw mut import,
            )
        };
        if ret < 0 {
            return Err(format!(
                "DMA_BUF_IOCTL_IMPORT_SYNC_FILE failed: {}",
                io::Error::last_os_error()
            ));
        }
        Ok(())
    }
}
