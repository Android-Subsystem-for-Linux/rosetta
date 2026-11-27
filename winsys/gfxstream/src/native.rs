use crate::bridge::{ffi, sys};
use cxx::{SharedPtr, UniquePtr};
use std::{
    os::fd::{FromRawFd, OwnedFd},
    pin::Pin,
    ptr::{self, NonNull},
};

struct Format {
    ahb: u32,
    drm: u32,
    virgl: u32,
}

pub(super) struct Window {
    device: UniquePtr<ffi::VirtGpuDevice>,
    native: NonNull<ffi::EmulatedANativeWindow>,
    format: Format,
}

impl Window {
    pub fn new(width: u16, height: u16, rgba: bool) -> Result<Self, String> {
        let device = ffi::create_device(sys::VirtGpuCapset::kCapsetNone, -1);
        if device.is_null() {
            return Err("gfxstream could not open the virtio GPU device".into());
        }
        // SAFETY: the upstream platform factory returns a newly allocated device to its caller.
        let device = unsafe { UniquePtr::from_raw(device) };
        let format = if rgba {
            Format {
                ahb: sys::WINSYS_AHB_RGBA,
                drm: sys::WINSYS_DRM_RGBA,
                virgl: sys::WINSYS_VIRGL_RGBA,
            }
        } else {
            Format {
                ahb: sys::WINSYS_AHB_BGRA,
                drm: sys::WINSYS_DRM_BGRA,
                virgl: sys::WINSYS_VIRGL_BGRA,
            }
        };
        let native = NonNull::new(ffi::new_window(width.into(), height.into(), format.ahb))
            .ok_or("could not allocate a gfxstream native window")?;
        Ok(Self {
            device,
            native,
            format,
        })
    }

    fn native(&mut self) -> Pin<&mut ffi::EmulatedANativeWindow> {
        // SAFETY: our reference retains this allocation. The EGL window lock
        // serializes native queue operations and no Rust reference crosses a swap.
        unsafe { Pin::new_unchecked(self.native.as_mut()) }
    }

    pub fn handle(&mut self) -> usize {
        self.native().handle()
    }

    pub fn allocate(&mut self, size: (u16, u16)) -> Result<Buffer, String> {
        let (w, h) = (u32::from(size.0), u32::from(size.1));
        let stride = w * 4;
        let bytes = stride
            .checked_mul(h)
            .ok_or_else(|| format!("virtio color buffer {w}x{h} exceeds 4 GiB"))?;
        let flags = sys::VIRGL_BIND_RENDER_TARGET | sys::VIRGL_BIND_LINEAR | sys::VIRGL_BIND_SHARED;
        let mut resource = self.device.pin_mut().create_resource(
            w,
            h,
            stride,
            bytes,
            self.format.virgl,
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
        let native = ffi::new_buffer(w, h, self.format.drm, resource.clone());
        Ok(Buffer {
            resource,
            native,
            mapping: SharedPtr::null(),
            width: w,
            height: h,
            bytes: bytes as usize,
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
    resource: SharedPtr<ffi::VirtGpuResource>,
    native: UniquePtr<ffi::EmulatedAHardwareBuffer>,
    mapping: SharedPtr<ffi::VirtGpuResourceMapping>,
    width: u32,
    height: u32,
    bytes: usize,
}

impl Buffer {
    pub fn dmabuf(&mut self) -> Result<OwnedFd, String> {
        let mut handle = sys::VirtGpuExternalHandle {
            osHandle: -1,
            type_: 0,
        };
        // SAFETY: export is serialized by the window; the other shared owner is the EGL buffer.
        let result = unsafe { self.resource.pin_mut_unchecked() }.export(&mut handle);
        if result != 0 || handle.osHandle < 0 {
            return Err(format!("gfxstream DMA-BUF export failed: {result}"));
        }
        // SAFETY: a successful Linux export transfers one descriptor, including unsupported handle types.
        let fd = unsafe { OwnedFd::from_raw_fd(handle.osHandle as i32) };
        if handle.type_ != sys::VirtGpuHandleType_kMemHandleDmabuf {
            return Err(format!(
                "X11 DRI3 needs a DMA-BUF, gfxstream exported handle type {:#x}",
                handle.type_
            ));
        }
        Ok(fd)
    }

    pub fn pixels(&mut self) -> Result<&[u8], String> {
        // SAFETY: the window serializes access and has already waited for the submitting GPU fence.
        let mut resource = unsafe { self.resource.pin_mut_unchecked() };
        if self.mapping.is_null() {
            self.mapping = resource.as_mut().map();
        }
        if self.mapping.is_null() {
            return Err("gfxstream could not map the XImage resource".into());
        }
        let result = resource.as_mut().transfer(0, 0, self.width, self.height);
        if result != 0 {
            return Err(format!("gfxstream transfer from host failed: {result}"));
        }
        let result = resource.wait();
        if result != 0 {
            return Err(format!("waiting for the XImage transfer failed: {result}"));
        }
        // SAFETY: this buffer retains the mapped allocation. Its pixels are readable after the transfer.
        let data = unsafe { self.mapping.pin_mut_unchecked() }.data();
        if data.is_null() {
            return Err("gfxstream returned a null color mapping".into());
        }
        // SAFETY: the resource and mapping were created for width * height * 4 bytes.
        Ok(unsafe { std::slice::from_raw_parts(data, self.bytes) })
    }
}
