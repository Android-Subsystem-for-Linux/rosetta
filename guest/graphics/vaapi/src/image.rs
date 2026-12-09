//! VABuffer and VAImage management plus on-demand CPU NV12/P010 readback via dma-buf mmap.

use crate::{
    driver::{Buffer, Image, get_driver},
    picture::sync_surface_locked,
    sys,
    v4l2::dmabuf_sync,
};
use rustix::{
    io::Errno,
    mm::{MapFlags, ProtFlags, mmap, munmap},
};
use std::ffi::{c_float, c_int, c_short, c_uchar, c_uint, c_ushort, c_void};

pub unsafe extern "C" fn va_create_buffer(
    ctx: sys::VADriverContextP,
    _context: sys::VAContextID,
    buf_type: sys::VABufferType,
    size: c_uint,
    num_elements: c_uint,
    data: *mut c_void,
    buf_id: *mut sys::VABufferID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `buf_id`.
    let d = unsafe { get_driver(ctx) };
    let elem_count = if num_elements != 0 { num_elements } else { 1 };
    let total = (size as usize).saturating_mul(elem_count as usize).max(1);
    let mut mem = vec![0u8; total].into_boxed_slice();
    if !data.is_null() && size > 0 && num_elements > 0 {
        let copy_len = (size as usize).saturating_mul(num_elements as usize);
        // SAFETY: `data` points to `size * num_elements` readable bytes per libva contract.
        unsafe {
            std::ptr::copy_nonoverlapping(data.cast::<u8>(), mem.as_mut_ptr(), copy_len);
        }
    }
    let mut st = d.state.lock().unwrap();
    let id = st.alloc_id();
    st.buffers.insert(
        id,
        Buffer {
            buf_type,
            elem_size: size,
            num_elements,
            data: mem,
        },
    );
    // SAFETY: `buf_id` is a valid out-pointer from libva.
    unsafe { *buf_id = id };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_buffer_set_num_elements(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    num: c_uint,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let Some(b) = st.buffers.get_mut(&buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    if (b.elem_size as usize).saturating_mul(num as usize) > b.data.len() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    b.num_elements = num;
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_map_buffer(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    pbuf: *mut *mut c_void,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `pbuf`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let Some(b) = st.buffers.get_mut(&buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    // SAFETY: `pbuf` is a valid out-pointer and `b.data` is a boxed slice whose address stays stable until `vaDestroyBuffer`.
    unsafe { *pbuf = b.data.as_mut_ptr().cast::<c_void>() };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_unmap_buffer(
    _ctx: sys::VADriverContextP,
    _buf_id: sys::VABufferID,
) -> sys::VAStatus {
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_destroy_buffer(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let removed = d.state.lock().unwrap().buffers.remove(&buf_id).is_some();
    if removed {
        sys::VA_STATUS_SUCCESS as sys::VAStatus
    } else {
        sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus
    }
}

pub unsafe extern "C" fn va_buffer_info(
    ctx: sys::VADriverContextP,
    buf_id: sys::VABufferID,
    buf_type: *mut sys::VABufferType,
    size: *mut c_uint,
    num: *mut c_uint,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let st = d.state.lock().unwrap();
    let Some(b) = st.buffers.get(&buf_id) else {
        return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
    };
    // SAFETY: Each optional out-pointer is checked for null before writing.
    unsafe {
        if !buf_type.is_null() {
            *buf_type = b.buf_type;
        }
        if !size.is_null() {
            *size = b.elem_size;
        }
        if !num.is_null() {
            *num = b.num_elements;
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_query_image_formats(
    ctx: sys::VADriverContextP,
    list: *mut sys::VAImageFormat,
    num: *mut c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`, `list` (size >= max_image_formats = 4), and `num`.
    let d = unsafe { get_driver(ctx) };
    let mut n = 0usize;
    let mut push_fmt = |fourcc: u32, bpp: u32| {
        // SAFETY: `VAImageFormat` is a POD struct where all-zero is valid; `n < 4`.
        let mut fmt: sys::VAImageFormat = unsafe { std::mem::zeroed() };
        fmt.fourcc = fourcc;
        fmt.byte_order = sys::VA_LSB_FIRST;
        fmt.bits_per_pixel = bpp;
        // SAFETY: `list` has room for up to `max_image_formats` (4) entries.
        unsafe { *list.add(n) = fmt };
        n += 1;
    };
    push_fmt(sys::VA_FOURCC_NV12, 12);
    if d.caps.has_p010 {
        push_fmt(sys::VA_FOURCC_P010, 24);
    }
    // SAFETY: `num` is a valid out-pointer from libva.
    unsafe { *num = n as c_int };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_create_image(
    ctx: sys::VADriverContextP,
    format: *mut sys::VAImageFormat,
    width: c_int,
    height: c_int,
    image: *mut sys::VAImage,
) -> sys::VAStatus {
    if format.is_null() || image.is_null() || width <= 0 || height <= 0 {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: `format` was checked non-null.
    let fmt = unsafe { *format };
    if fmt.fourcc != sys::VA_FOURCC_NV12 && fmt.fourcc != sys::VA_FOURCC_P010 {
        return sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus;
    }
    let w = ((width as u32) + 1) & !1;
    let h = ((height as u32) + 1) & !1;
    let bpp = if fmt.fourcc == sys::VA_FOURCC_P010 {
        2
    } else {
        1
    };
    let pitch = w * bpp;
    let y_size = pitch * h;
    let total = y_size + pitch * (h / 2);

    let mut buf_id = sys::VA_INVALID_ID;
    // SAFETY: `ctx` is valid and `buf_id` is a valid local out-pointer.
    let st = unsafe {
        va_create_buffer(
            ctx,
            0,
            sys::VAImageBufferType,
            total,
            1,
            std::ptr::null_mut(),
            &mut buf_id,
        )
    };
    if st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
        return st;
    }

    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut state = d.state.lock().unwrap();
    let id = state.alloc_id();
    state.images.insert(
        id,
        Image {
            buf_id,
            format: fmt,
            width: w,
            height: h,
        },
    );

    // SAFETY: `image` was checked non-null; `VAImage` is a POD struct.
    let img_out = unsafe { &mut *image };
    // SAFETY: All-zero is a valid `VAImage`.
    *img_out = unsafe { std::mem::zeroed() };
    img_out.image_id = id;
    img_out.buf = buf_id;
    img_out.format = fmt;
    img_out.width = width as c_ushort;
    img_out.height = height as c_ushort;
    img_out.data_size = total;
    img_out.num_planes = 2;
    img_out.pitches[0] = pitch;
    img_out.pitches[1] = pitch;
    img_out.offsets[0] = 0;
    img_out.offsets[1] = y_size;
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_derive_image(
    _ctx: sys::VADriverContextP,
    _surface: sys::VASurfaceID,
    _image: *mut sys::VAImage,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus
}

pub unsafe extern "C" fn va_destroy_image(
    ctx: sys::VADriverContextP,
    image_id: sys::VAImageID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let Some(img) = st.images.remove(&image_id) else {
        return sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus;
    };
    st.buffers.remove(&img.buf_id);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub unsafe extern "C" fn va_get_image(
    ctx: sys::VADriverContextP,
    surface: sys::VASurfaceID,
    x: c_int,
    y: c_int,
    width: c_uint,
    height: c_uint,
    image_id: sys::VAImageID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let (dmabuf_fd, f, img_w, img_h, dst_buf_id) = {
        let mut st = d.state.lock().unwrap();
        if !st.surfaces.contains_key(&surface) {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        }
        if !st.images.contains_key(&image_id) {
            return sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus;
        }
        let sync_st = sync_surface_locked(&mut st, surface);
        if sync_st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
            return sync_st;
        }
        let Some((f, owner_ctx)) = st
            .surfaces
            .get(&surface)
            .and_then(|s| Some((s.frame?, s.owner_ctx?)))
        else {
            return sys::VA_STATUS_ERROR_INVALID_SURFACE as sys::VAStatus;
        };
        let img = st.images.get(&image_id).unwrap();
        let expected_va_fourcc = if f.fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
            sys::VA_FOURCC_P010
        } else {
            sys::VA_FOURCC_NV12
        };
        if img.format.fourcc != expected_va_fourcc {
            return sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus;
        }
        let (img_w, img_h, dst_buf_id) = (img.width, img.height, img.buf_id);
        if !st.buffers.contains_key(&dst_buf_id) {
            return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
        }
        let Some(dec) = st.contexts.get(&owner_ctx).and_then(|c| c.dec.as_ref()) else {
            return sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus;
        };
        let Ok(fd) = dec.export_capture_dmabuf(f.cap_index) else {
            return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
        };
        (fd, f, img_w, img_h, dst_buf_id)
    };

    let map_len = (f.uv_offset as usize)
        .saturating_add((f.stride_uv as usize).saturating_mul((f.height / 2) as usize))
        .max(f.sizeimage as usize);
    // SAFETY: `dmabuf_fd` is a valid exported dma-buf FD of at least `map_len` bytes.
    let Ok(mapped) = (unsafe {
        mmap(
            std::ptr::null_mut(),
            map_len,
            ProtFlags::READ,
            MapFlags::SHARED,
            &dmabuf_fd,
            0,
        )
    }) else {
        return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
    };

    let sync_ok = match dmabuf_sync(
        &dmabuf_fd,
        u64::from(sys::DMA_BUF_SYNC_START | sys::DMA_BUF_SYNC_READ),
    ) {
        Ok(()) => true,
        Err(Errno::NOTTY | Errno::INVAL) => false,
        Err(_) => {
            // SAFETY: `mapped` was returned by `mmap` with `map_len` bytes.
            let _ = unsafe { munmap(mapped, map_len) };
            return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
        }
    };

    let status = {
        let mut st = d.state.lock().unwrap();
        if let Some(dst_buf) = st.buffers.get_mut(&dst_buf_id) {
            // SAFETY: `mapped` is readable for `map_len` bytes while synced for CPU read.
            let src = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), map_len) };
            let dst = &mut dst_buf.data;
            let ux = x.max(0) as u32;
            let uy = y.max(0) as u32;
            let copy_w = width.min(img_w).min(f.width.saturating_sub(ux));
            let copy_h = height.min(img_h).min(f.height.saturating_sub(uy));
            let bpp = if f.fourcc == sys::ASL_V4L2_PIX_FMT_P010 {
                2usize
            } else {
                1usize
            };
            let dst_pitch = (img_w as usize) * bpp;
            let row_bytes = (copy_w as usize) * bpp;
            let x_bytes = (ux as usize) * bpp;
            let uv_x_bytes = ((ux & !1) as usize) * bpp;

            for r in 0..(copy_h as usize) {
                let s_off = (uy as usize + r) * (f.stride_y as usize) + x_bytes;
                let d_off = r * dst_pitch;
                if s_off + row_bytes <= src.len() && d_off + row_bytes <= dst.len() {
                    dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
                }
            }
            let dst_uv_base = dst_pitch * (img_h as usize);
            let src_uv_base = f.uv_offset as usize;
            for r in 0..((copy_h / 2) as usize) {
                let s_off =
                    src_uv_base + ((uy / 2) as usize + r) * (f.stride_uv as usize) + uv_x_bytes;
                let d_off = dst_uv_base + r * dst_pitch;
                if s_off + row_bytes <= src.len() && d_off + row_bytes <= dst.len() {
                    dst[d_off..d_off + row_bytes].copy_from_slice(&src[s_off..s_off + row_bytes]);
                }
            }
            sys::VA_STATUS_SUCCESS as sys::VAStatus
        } else {
            sys::VA_STATUS_ERROR_INVALID_BUFFER as sys::VAStatus
        }
    };

    if sync_ok {
        let _ = dmabuf_sync(
            &dmabuf_fd,
            u64::from(sys::DMA_BUF_SYNC_END | sys::DMA_BUF_SYNC_READ),
        );
    }
    // SAFETY: `mapped` was returned by `mmap` with `map_len` bytes.
    let _ = unsafe { munmap(mapped, map_len) };
    status
}

pub unsafe extern "C" fn va_put_image(
    _ctx: sys::VADriverContextP,
    _s: sys::VASurfaceID,
    _i: sys::VAImageID,
    _sx: c_int,
    _sy: c_int,
    _sw: c_uint,
    _sh: c_uint,
    _dx: c_int,
    _dy: c_int,
    _dw: c_uint,
    _dh: c_uint,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_set_image_palette(
    _ctx: sys::VADriverContextP,
    _image: sys::VAImageID,
    _palette: *mut c_uchar,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_query_surface_error(
    _ctx: sys::VADriverContextP,
    _surface: sys::VASurfaceID,
    _error_status: sys::VAStatus,
    error_info: *mut *mut c_void,
) -> sys::VAStatus {
    if !error_info.is_null() {
        // SAFETY: `error_info` was checked non-null.
        unsafe { *error_info = std::ptr::null_mut() };
    }
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_put_surface(
    _ctx: sys::VADriverContextP,
    _surface: sys::VASurfaceID,
    _draw: *mut c_void,
    _sx: c_short,
    _sy: c_short,
    _sw: c_ushort,
    _sh: c_ushort,
    _dx: c_short,
    _dy: c_short,
    _dw: c_ushort,
    _dh: c_ushort,
    _cliprects: *mut sys::VARectangle,
    _num_cliprects: c_uint,
    _flags: c_uint,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_create_subpicture(
    _ctx: sys::VADriverContextP,
    _image: sys::VAImageID,
    _subpicture: *mut sys::VASubpictureID,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_destroy_subpicture(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_set_subpicture_image(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _image: sys::VAImageID,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_set_subpicture_chromakey(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _cmin: c_uint,
    _cmax: c_uint,
    _cmask: c_uint,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_set_subpicture_global_alpha(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _global_alpha: c_float,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn va_associate_subpicture(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _targets: *mut sys::VASurfaceID,
    _num_targets: c_int,
    _sx: c_short,
    _sy: c_short,
    _sw: c_ushort,
    _sh: c_ushort,
    _dx: c_short,
    _dy: c_short,
    _dw: c_ushort,
    _dh: c_ushort,
    _flags: c_uint,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub unsafe extern "C" fn va_deassociate_subpicture(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _targets: *mut sys::VASurfaceID,
    _num_targets: c_int,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}
