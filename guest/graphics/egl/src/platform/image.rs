use super::*;
use crate::{
    bridge::{ffi, sys},
    display::ImportedImage,
};
use cxx::UniquePtr;
use std::sync::{LazyLock, Mutex};

const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

const SUPPORTED_DMABUF_FORMATS: [u32; 9] = [
    sys::ASL_DRM_RGBA,
    sys::ASL_DRM_XBGR,
    sys::ASL_DRM_BGRA,
    sys::ASL_DRM_XRGB,
    sys::ASL_DRM_ABGR2101010,
    sys::ASL_DRM_XBGR2101010,
    sys::ASL_DRM_ABGR16161616F,
    sys::ASL_DRM_NV12,
    sys::ASL_DRM_P010,
];

struct ImportDevice(UniquePtr<ffi::VirtGpuDevice>);

// SAFETY: `ImportDevice` is only accessed while holding `IMPORT_DEVICE`'s mutex,
// and `DrmVirtGpuDevice::importBlob` performs thread-safe DRM ioctls on its render FD.
unsafe impl Send for ImportDevice {}

static IMPORT_DEVICE: LazyLock<Mutex<Option<ImportDevice>>> = LazyLock::new(|| Mutex::new(None));

fn map_fourcc_to_ahb_drm(fourcc: u32) -> Option<u32> {
    // Mesa's EmulatedAHardwareBuffer::getAndroidFormat maps canonical fourccs in
    // GetDrmFormatInfoMap(); XBGR/XRGB variants share the same memory layout.
    match fourcc {
        sys::ASL_DRM_RGBA | sys::ASL_DRM_XBGR => Some(sys::ASL_DRM_RGBA),
        sys::ASL_DRM_BGRA | sys::ASL_DRM_XRGB => Some(sys::ASL_DRM_BGRA),
        sys::ASL_DRM_ABGR2101010 | sys::ASL_DRM_XBGR2101010 => Some(sys::ASL_DRM_ABGR2101010),
        sys::ASL_DRM_ABGR16161616F => Some(sys::ASL_DRM_ABGR16161616F),
        // EmulatedAHardwareBuffer maps NV12 to HAL_PIXEL_FORMAT_YCBCR_420_888; for external v4l2
        // frames (both NV12 and 10-bit P010), the host resolver binds the real MediaCodec AHB.
        sys::ASL_DRM_NV12 | sys::ASL_DRM_P010 => Some(sys::ASL_DRM_NV12),
        _ => None,
    }
}

fn plane0_bytes_per_pixel(fourcc: u32) -> i32 {
    match fourcc {
        sys::ASL_DRM_ABGR16161616F => 8,
        sys::ASL_DRM_P010 => 2,
        sys::ASL_DRM_NV12 => 1,
        _ => 4,
    }
}

fn is_yuv_fourcc(fourcc: u32) -> bool {
    matches!(fourcc, sys::ASL_DRM_NV12 | sys::ASL_DRM_P010)
}

fn max_planes_for_fourcc(fourcc: u32) -> usize {
    if is_yuv_fourcc(fourcc) { 2 } else { 1 }
}

struct DmabufAttrs {
    width: i32,
    height: i32,
    fourcc: u32,
    fd: i32,
}

fn attr_to_i32(v: i64) -> Result<i32, u32> {
    i32::try_from(v).map_err(|_| e::BAD_PARAMETER)
}

fn attr_to_u32(v: i64) -> Result<u32, u32> {
    if (i64::from(i32::MIN)..=i64::from(u32::MAX)).contains(&v) {
        Ok(v as u32)
    } else {
        Err(e::BAD_PARAMETER)
    }
}

fn fd_inode_id(fd: i32) -> Option<(libc::dev_t, libc::ino_t)> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `fstat` writes one `libc::stat` on success.
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: `fstat` returned 0, so `st` is initialized.
    let st = unsafe { st.assume_init() };
    Some((st.st_dev, st.st_ino))
}

fn parse_modifier(lo: Option<u32>, hi: Option<u32>) -> Result<Option<u64>, u32> {
    if lo.is_some() != hi.is_some() {
        return Err(e::BAD_PARAMETER);
    }
    let Some((lo, hi)) = lo.zip(hi) else {
        return Ok(None);
    };
    let modifier = (u64::from(hi) << 32) | u64::from(lo);
    if modifier != DRM_FORMAT_MOD_LINEAR && modifier != DRM_FORMAT_MOD_INVALID {
        return Err(e::BAD_MATCH);
    }
    Ok(Some(modifier))
}

fn parse_dmabuf_attrs(pairs: &[(u32, i64)]) -> Result<DmabufAttrs, u32> {
    let mut width = None;
    let mut height = None;
    let mut fourcc = None;
    let mut fd = None;
    let mut offset = None;
    let mut pitch = None;
    let mut mod_lo = None;
    let mut mod_hi = None;
    let mut plane1_fd = None;
    let mut plane1_offset = None;
    let mut plane1_pitch = None;
    let mut plane1_mod_lo = None;
    let mut plane1_mod_hi = None;
    let mut extra_plane_idx: usize = 0;

    for &(k, v) in pairs {
        match k {
            e::WIDTH => width = Some(attr_to_i32(v)?),
            e::HEIGHT => height = Some(attr_to_i32(v)?),
            e::LINUX_DRM_FOURCC_EXT => fourcc = Some(attr_to_u32(v)?),
            e::DMA_BUF_PLANE0_FD_EXT => fd = Some(attr_to_i32(v)?),
            e::DMA_BUF_PLANE0_OFFSET_EXT => offset = Some(attr_to_i32(v)?),
            e::DMA_BUF_PLANE0_PITCH_EXT => pitch = Some(attr_to_i32(v)?),
            e::DMA_BUF_PLANE0_MODIFIER_LO_EXT => mod_lo = Some(attr_to_u32(v)?),
            e::DMA_BUF_PLANE0_MODIFIER_HI_EXT => mod_hi = Some(attr_to_u32(v)?),
            e::IMAGE_PRESERVED_KHR
            | e::YUV_COLOR_SPACE_HINT_EXT
            | e::SAMPLE_RANGE_HINT_EXT
            | e::YUV_CHROMA_HORIZONTAL_SITING_HINT_EXT
            | e::YUV_CHROMA_VERTICAL_SITING_HINT_EXT => {}
            e::DMA_BUF_PLANE1_FD_EXT => {
                let p1_fd = attr_to_i32(v)?;
                if p1_fd < 0 {
                    return Err(e::BAD_PARAMETER);
                }
                plane1_fd = Some(p1_fd);
                extra_plane_idx = extra_plane_idx.max(1);
            }
            e::DMA_BUF_PLANE1_OFFSET_EXT => {
                let p1_off = attr_to_i32(v)?;
                if p1_off < 0 {
                    return Err(e::BAD_PARAMETER);
                }
                plane1_offset = Some(p1_off);
                extra_plane_idx = extra_plane_idx.max(1);
            }
            e::DMA_BUF_PLANE1_PITCH_EXT => {
                let p1_pitch = attr_to_i32(v)?;
                if p1_pitch <= 0 {
                    return Err(e::BAD_PARAMETER);
                }
                plane1_pitch = Some(p1_pitch);
                extra_plane_idx = extra_plane_idx.max(1);
            }
            e::DMA_BUF_PLANE1_MODIFIER_LO_EXT => {
                plane1_mod_lo = Some(attr_to_u32(v)?);
                extra_plane_idx = extra_plane_idx.max(1);
            }
            e::DMA_BUF_PLANE1_MODIFIER_HI_EXT => {
                plane1_mod_hi = Some(attr_to_u32(v)?);
                extra_plane_idx = extra_plane_idx.max(1);
            }
            e::DMA_BUF_PLANE2_FD_EXT
            | e::DMA_BUF_PLANE2_OFFSET_EXT
            | e::DMA_BUF_PLANE2_PITCH_EXT
            | e::DMA_BUF_PLANE2_MODIFIER_LO_EXT
            | e::DMA_BUF_PLANE2_MODIFIER_HI_EXT => {
                extra_plane_idx = extra_plane_idx.max(2);
            }
            e::DMA_BUF_PLANE3_FD_EXT
            | e::DMA_BUF_PLANE3_OFFSET_EXT
            | e::DMA_BUF_PLANE3_PITCH_EXT
            | e::DMA_BUF_PLANE3_MODIFIER_LO_EXT
            | e::DMA_BUF_PLANE3_MODIFIER_HI_EXT => {
                extra_plane_idx = extra_plane_idx.max(3);
            }
            _ => return Err(e::BAD_ATTRIBUTE),
        }
    }

    let (Some(width), Some(height), Some(fourcc), Some(fd), Some(offset), Some(pitch)) =
        (width, height, fourcc, fd, offset, pitch)
    else {
        return Err(e::BAD_PARAMETER);
    };
    if width <= 0 || height <= 0 || fd < 0 {
        return Err(e::BAD_PARAMETER);
    }
    if extra_plane_idx >= max_planes_for_fourcc(fourcc) {
        return Err(e::BAD_MATCH);
    }
    let plane0_mod = parse_modifier(mod_lo, mod_hi)?;
    let plane1_mod = parse_modifier(plane1_mod_lo, plane1_mod_hi)?;
    if let (Some(m0), Some(m1)) = (plane0_mod, plane1_mod)
        && m0 != m1
    {
        return Err(e::BAD_MATCH);
    }
    if let Some(p1_fd) = plane1_fd {
        let (Some(id0), Some(id1)) = (fd_inode_id(fd), fd_inode_id(p1_fd)) else {
            return Err(e::BAD_ACCESS);
        };
        if id0 != id1 {
            return Err(e::BAD_MATCH);
        }
    }
    let _ = (plane1_offset, plane1_pitch);
    let min_pitch = width
        .checked_mul(plane0_bytes_per_pixel(fourcc))
        .ok_or(e::BAD_PARAMETER)?;
    if offset != 0 || pitch < min_pitch {
        return Err(e::BAD_MATCH);
    }
    Ok(DmabufAttrs {
        width,
        height,
        fourcc,
        fd,
    })
}

fn import_dmabuf_image(d: EGLDisplay, raw: EGLDisplay, pairs: &[(u32, i64)]) -> EGLImageKHR {
    let attrs = match parse_dmabuf_attrs(pairs) {
        Ok(a) => a,
        Err(err) => {
            backend::error(err);
            return ptr::null();
        }
    };
    let Some(ahb_fourcc) = map_fourcc_to_ahb_drm(attrs.fourcc) else {
        backend::error(e::BAD_MATCH);
        return ptr::null();
    };
    // EGL_EXT_image_dma_buf_import leaves FD ownership with the caller, whereas
    // DrmVirtGpuDevice::importBlob closes handle.osHandle. Duplicate first.
    // SAFETY: `attrs.fd` is a caller-supplied non-negative file descriptor.
    let dup_fd = unsafe { libc::fcntl(attrs.fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup_fd < 0 {
        backend::error(e::BAD_ACCESS);
        return ptr::null();
    }
    let resource = {
        let mut guard = backend::lock_unpoisoned(&IMPORT_DEVICE);
        let dev = if let Some(d) = guard.as_mut() {
            d
        } else {
            let raw_dev = ffi::create_device(sys::VirtGpuCapset::kCapsetNone, -1);
            if raw_dev.is_null() {
                // SAFETY: `dup_fd` is owned here and unused on error.
                unsafe { libc::close(dup_fd) };
                backend::error(e::BAD_ALLOC);
                return ptr::null();
            }
            // SAFETY: `createPlatformVirtGpuDevice` returns a newly allocated device.
            guard.insert(ImportDevice(unsafe { UniquePtr::from_raw(raw_dev) }))
        };
        ffi::import_dmabuf(dev.0.pin_mut(), dup_fd)
    };
    if resource.is_null() {
        backend::error(e::BAD_ALLOC);
        return ptr::null();
    }
    let mut ahb = ffi::new_buffer(
        attrs.width as u32,
        attrs.height as u32,
        ahb_fourcc,
        resource.clone(),
    );
    let client_buf = ahb.pin_mut().handle().cast::<c_void>();
    let img = call!(
        CreateImageKHR,
        ptr::null(),
        raw,
        ptr::null(),
        e::NATIVE_BUFFER_ANDROID,
        client_buf,
        ptr::null()
    );
    if img.is_null() {
        return ptr::null();
    }
    display::insert_image(d, img, ImportedImage::new(resource, ahb));
    img
}

fn create_image_common(
    d: EGLDisplay,
    ctx: EGLContext,
    target_kind: EGLenum,
    buffer: EGLClientBuffer,
    pairs: &[(u32, i64)],
) -> EGLImageKHR {
    if target_kind == e::LINUX_DMA_BUF_EXT {
        let Some(logical) = display::require_initialized(d) else {
            return ptr::null();
        };
        if !ctx.is_null() {
            backend::error(e::BAD_CONTEXT);
            return ptr::null();
        }
        if !buffer.is_null() {
            backend::error(e::BAD_PARAMETER);
            return ptr::null();
        }
        return import_dmabuf_image(d, logical.raw as EGLDisplay, pairs);
    }
    let raw = target!(d, ctx, &[], ptr::null());
    let mut int_attrs = Vec::with_capacity(pairs.len() * 2 + 1);
    for &(k, v) in pairs {
        let (Ok(k32), Ok(v32)) = (i32::try_from(k), i32::try_from(v)) else {
            backend::error(e::BAD_ATTRIBUTE);
            return ptr::null();
        };
        int_attrs.push(k32);
        int_attrs.push(v32);
    }
    int_attrs.push(e::NONE as i32);
    call!(
        CreateImageKHR,
        ptr::null(),
        raw,
        ctx,
        target_kind,
        buffer,
        int_attrs.as_ptr()
    )
}

pub unsafe fn CreateImage(
    d: EGLDisplay,
    ctx: EGLContext,
    target_kind: EGLenum,
    buffer: EGLClientBuffer,
    attrs: *const EGLAttrib,
) -> EGLImage {
    // SAFETY: caller supplies a valid EGL_NONE-terminated EGLAttrib list (or null).
    let pairs = match unsafe { collect_attr_pairs(attrs) } {
        Ok(p) => p,
        Err(err) => {
            backend::error(err);
            return ptr::null();
        }
    };
    create_image_common(d, ctx, target_kind, buffer, &pairs)
}

pub unsafe fn CreateImageKHR(
    d: EGLDisplay,
    ctx: EGLContext,
    target_kind: EGLenum,
    buffer: EGLClientBuffer,
    attrs: *const EGLint,
) -> EGLImageKHR {
    // SAFETY: caller supplies a valid EGL_NONE-terminated EGLint list (or null).
    let pairs = match unsafe { collect_attr_pairs(attrs) } {
        Ok(p) => p,
        Err(err) => {
            backend::error(err);
            return ptr::null();
        }
    };
    create_image_common(d, ctx, target_kind, buffer, &pairs)
}

pub unsafe fn DestroyImage(d: EGLDisplay, image: EGLImage) -> EGLBoolean {
    // SAFETY: EGL 1.5 EGLImage shares handles with EGLImageKHR in this implementation.
    unsafe { DestroyImageKHR(d, image) }
}

pub unsafe fn DestroyImageKHR(d: EGLDisplay, image: EGLImageKHR) -> EGLBoolean {
    let raw = target!(d, ptr::null(), &[], e::FALSE);
    let r = call!(DestroyImageKHR, e::FALSE, raw, image);
    if r != e::FALSE {
        display::remove_image(d, image);
    }
    r
}

pub unsafe fn QueryDmaBufFormatsEXT(
    d: EGLDisplay,
    max_formats: EGLint,
    formats: *mut EGLint,
    num_formats: *mut EGLint,
) -> EGLBoolean {
    if display::require_initialized(d).is_none() {
        return e::FALSE;
    }
    if num_formats.is_null() || (!formats.is_null() && max_formats < 0) {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    let total = SUPPORTED_DMABUF_FORMATS.len();
    // SAFETY: `num_formats` is non-null; `formats` holds at least `max_formats` elements when non-null.
    unsafe {
        if formats.is_null() {
            *num_formats = total as EGLint;
        } else {
            let copied = total.min(max_formats as usize);
            for (i, &fmt) in SUPPORTED_DMABUF_FORMATS.iter().take(copied).enumerate() {
                *formats.add(i) = fmt as EGLint;
            }
            *num_formats = copied as EGLint;
        }
    }
    backend::success();
    e::TRUE
}

pub unsafe fn QueryDmaBufModifiersEXT(
    d: EGLDisplay,
    format: EGLint,
    max_modifiers: EGLint,
    modifiers: *mut EGLuint64KHR,
    external_only: *mut EGLBoolean,
    num_modifiers: *mut EGLint,
) -> EGLBoolean {
    if display::require_initialized(d).is_none() {
        return e::FALSE;
    }
    if num_modifiers.is_null() || (!modifiers.is_null() && max_modifiers < 0) {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    if !SUPPORTED_DMABUF_FORMATS.contains(&(format as u32)) {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    // SAFETY: caller provides valid output pointers matching EGL_EXT_image_dma_buf_import_modifiers.
    unsafe {
        if modifiers.is_null() {
            *num_modifiers = 1;
        } else if max_modifiers >= 1 {
            *modifiers = DRM_FORMAT_MOD_LINEAR;
            if !external_only.is_null() {
                *external_only = if is_yuv_fourcc(format as u32) {
                    e::TRUE
                } else {
                    e::FALSE
                };
            }
            *num_modifiers = 1;
        } else {
            *num_modifiers = 0;
        }
    }
    backend::success();
    e::TRUE
}
