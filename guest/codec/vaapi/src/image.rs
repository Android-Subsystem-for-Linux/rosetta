//! VAImage format enumeration, lifecycle, and image transfer dispatch (`vaGetImage` / `vaPutImage`).

mod xfer;
pub(crate) use xfer::{va_get_image, va_put_image};

use crate::{
    buffer::va_create_buffer,
    driver::{Image, get_driver},
    encode_params::align_even,
    sys,
};
use std::ffi::{c_int, c_short, c_uchar, c_uint, c_ushort, c_void};

pub(crate) struct ImageLayout {
    pub w: u32,
    pub h: u32,
    pub num_planes: u32,
    pub pitches: [u32; 2],
    pub offsets: [u32; 2],
    pub total: u32,
}

pub(crate) fn compute_image_layout(fourcc: u32, width: u32, height: u32) -> Option<ImageLayout> {
    if fourcc == sys::VA_FOURCC_NV12 || fourcc == sys::VA_FOURCC_P010 {
        let w = align_even(width);
        let h = align_even(height);
        let bpp = if fourcc == sys::VA_FOURCC_P010 { 2 } else { 1 };
        let pitch = w.checked_mul(bpp)?;
        let y_size = pitch.checked_mul(h)?;
        let total = y_size.checked_add(pitch.checked_mul(h / 2)?)?;
        return Some(ImageLayout {
            w,
            h,
            num_planes: 2,
            pitches: [pitch, pitch],
            offsets: [0, y_size],
            total,
        });
    }
    if matches!(
        fourcc,
        sys::VA_FOURCC_BGRA | sys::VA_FOURCC_BGRX | sys::VA_FOURCC_RGBA | sys::VA_FOURCC_RGBX
    ) {
        let pitch = width.checked_mul(4)?;
        let total = pitch.checked_mul(height)?;
        return Some(ImageLayout {
            w: width,
            h: height,
            num_planes: 1,
            pitches: [pitch, 0],
            offsets: [0, 0],
            total,
        });
    }
    None
}

fn make_image_format(fourcc: u32, bpp: u32, depth: u32, masks: [u32; 4]) -> sys::VAImageFormat {
    // SAFETY: `VAImageFormat` is a POD struct where all-zero is valid.
    let mut fmt: sys::VAImageFormat = unsafe { std::mem::zeroed() };
    fmt.fourcc = fourcc;
    fmt.byte_order = sys::VA_LSB_FIRST;
    fmt.bits_per_pixel = bpp;
    fmt.depth = depth;
    fmt.red_mask = masks[0];
    fmt.green_mask = masks[1];
    fmt.blue_mask = masks[2];
    fmt.alpha_mask = masks[3];
    fmt
}

pub(crate) unsafe extern "C" fn va_query_image_formats(
    ctx: sys::VADriverContextP,
    list: *mut sys::VAImageFormat,
    num: *mut c_int,
) -> sys::VAStatus {
    if list.is_null() || num.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` and `list` (size >= max_image_formats = 8).
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut fmts = Vec::with_capacity(6);
    fmts.push(make_image_format(sys::VA_FOURCC_NV12, 12, 0, [0; 4]));
    if d.caps.dec.has_p010 {
        fmts.push(make_image_format(sys::VA_FOURCC_P010, 24, 0, [0; 4]));
    }
    fmts.push(make_image_format(
        sys::VA_FOURCC_BGRA,
        32,
        32,
        [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0xff00_0000],
    ));
    fmts.push(make_image_format(
        sys::VA_FOURCC_BGRX,
        32,
        24,
        [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0x0000_0000],
    ));
    fmts.push(make_image_format(
        sys::VA_FOURCC_RGBA,
        32,
        32,
        [0x0000_00ff, 0x0000_ff00, 0x00ff_0000, 0xff00_0000],
    ));
    fmts.push(make_image_format(
        sys::VA_FOURCC_RGBX,
        32,
        24,
        [0x0000_00ff, 0x0000_ff00, 0x00ff_0000, 0x0000_0000],
    ));
    // SAFETY: `list` has room for up to `max_image_formats` (8 >= 6) entries and `num` is non-null.
    unsafe {
        std::ptr::copy_nonoverlapping(fmts.as_ptr(), list, fmts.len());
        *num = fmts.len() as c_int;
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_create_image(
    ctx: sys::VADriverContextP,
    format: *mut sys::VAImageFormat,
    width: c_int,
    height: c_int,
    image: *mut sys::VAImage,
) -> sys::VAStatus {
    if format.is_null()
        || image.is_null()
        || width <= 0
        || height <= 0
        || width > c_int::from(u16::MAX)
        || height > c_int::from(u16::MAX)
    {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: `format` was checked non-null.
    let fmt = unsafe { *format };
    let Some(layout) = compute_image_layout(fmt.fourcc, width as u32, height as u32) else {
        return sys::VA_STATUS_ERROR_INVALID_IMAGE_FORMAT as sys::VAStatus;
    };

    let mut buf_id = sys::VA_INVALID_ID;
    // SAFETY: `ctx` is valid and `buf_id` is a valid local out-pointer.
    let st = unsafe {
        va_create_buffer(
            ctx,
            0,
            sys::VAImageBufferType,
            layout.total,
            1,
            std::ptr::null_mut(),
            &mut buf_id,
        )
    };
    if st != sys::VA_STATUS_SUCCESS as sys::VAStatus {
        return st;
    }

    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut state = d.lock_state();
    let id = state.alloc_id();
    state.images.insert(
        id,
        Image {
            buf_id,
            format: fmt,
            width: layout.w,
            height: layout.h,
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
    img_out.data_size = layout.total;
    img_out.num_planes = layout.num_planes;
    img_out.pitches[0] = layout.pitches[0];
    img_out.pitches[1] = layout.pitches[1];
    img_out.offsets[0] = layout.offsets[0];
    img_out.offsets[1] = layout.offsets[1];
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_derive_image(
    _ctx: sys::VADriverContextP,
    _surface: sys::VASurfaceID,
    _image: *mut sys::VAImage,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_destroy_image(
    ctx: sys::VADriverContextP,
    image_id: sys::VAImageID,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    let Some(img) = st.images.remove(&image_id) else {
        return sys::VA_STATUS_ERROR_INVALID_IMAGE as sys::VAStatus;
    };
    st.buffers.remove(&img.buf_id);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_set_image_palette(
    _ctx: sys::VADriverContextP,
    _image: sys::VAImageID,
    _palette: *mut c_uchar,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_query_surface_error(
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

#[allow(
    clippy::too_many_arguments,
    reason = "VA-API `vaPutSurface` C ABI vtable entry requires exact 14-parameter signature"
)]
pub(crate) unsafe extern "C" fn va_put_surface(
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
