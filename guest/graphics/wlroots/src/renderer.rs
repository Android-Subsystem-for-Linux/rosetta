//! `wlr_renderer` and `wlr_texture` uploading 2D `wl_shm` dirty rects into shared `memfd`s and
//! importing 3D `zwp_linux_dmabuf_v1` PRIME buffers zero-copy via `/dev/dri/renderD128`.

use crate::{
    allocator::swapchain_buffer_from_wlr,
    control::{AslControl, close_if_valid},
    drm_import::{import_dmabuf_cb_handle, open_render_node},
    render_pass::begin_render_pass,
    sys::{
        ASL_TRANSFORM_FLIP_H, ASL_TRANSFORM_FLIP_H_ROT_90, ASL_TRANSFORM_FLIP_V,
        ASL_TRANSFORM_FLIP_V_ROT_90, ASL_TRANSFORM_NONE, ASL_TRANSFORM_ROT_90,
        ASL_TRANSFORM_ROT_180, ASL_TRANSFORM_ROT_270, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888,
        DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DRM_MOD_INVALID, DRM_MOD_LINEAR,
        WL_OUTPUT_TRANSFORM_90, WL_OUTPUT_TRANSFORM_180, WL_OUTPUT_TRANSFORM_270,
        WL_OUTPUT_TRANSFORM_FLIPPED, WL_OUTPUT_TRANSFORM_FLIPPED_90,
        WL_OUTPUT_TRANSFORM_FLIPPED_180, WL_OUTPUT_TRANSFORM_FLIPPED_270,
        WL_OUTPUT_TRANSFORM_NORMAL, WLR_BUFFER_CAP_DATA_PTR, WLR_BUFFER_DATA_PTR_ACCESS_READ,
        container_of, pixman_region32_extents, pixman_region32_rectangles, pixman_region32_t,
        wl_list_remove, wl_listener, wl_output_transform, wl_signal_add, wlr_buffer,
        wlr_buffer_begin_data_ptr_access, wlr_buffer_end_data_ptr_access, wlr_buffer_get_dmabuf,
        wlr_buffer_pass_options, wlr_dmabuf_attributes, wlr_drm_format_set, wlr_drm_format_set_add,
        wlr_drm_format_set_finish, wlr_render_pass, wlr_renderer, wlr_renderer_impl,
        wlr_renderer_init, wlr_texture, wlr_texture_destroy, wlr_texture_impl, wlr_texture_init,
    },
};
use std::{
    ffi::{c_int, c_void},
    mem,
    os::fd::RawFd,
    ptr,
};

const MAX_INDIVIDUAL_DAMAGE_RECTS: usize = 16;

static SHM_FORMATS: [u32; 4] = [
    DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XRGB8888,
    DRM_FORMAT_ABGR8888,
    DRM_FORMAT_XBGR8888,
];

#[derive(Clone, Copy)]
pub(crate) struct TextureInfo {
    pub(crate) cb_handle: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) dmabuf_buf: *mut wlr_buffer,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TextureKind {
    Shm,
    Dmabuf,
}

#[repr(C)]
struct AslRenderer {
    base: wlr_renderer,
    ctrl: *mut AslControl,
    drm_fd: RawFd,
    render_formats: wlr_drm_format_set,
    dmabuf_formats: wlr_drm_format_set,
    next_shm_id: u32,
    bgra_supported: bool,
}

#[repr(C)]
struct AslTexture {
    base: wlr_texture,
    renderer: *mut AslRenderer,
    kind: TextureKind,
    cb_handle: u32,
    drm_format: u32,
    shm_id: u32,
    memfd: RawFd,
    mapped: *mut u8,
    mapped_size: usize,
    stride: u32,
    dmabuf_buf: *mut wlr_buffer,
    dmabuf_destroy: wl_listener,
}

static ASL_RENDERER_IMPL: wlr_renderer_impl = wlr_renderer_impl {
    bind_buffer: None,
    begin: None,
    end: None,
    clear: None,
    scissor: None,
    render_subtexture_with_matrix: None,
    render_quad_with_matrix: None,
    get_shm_texture_formats: Some(asl_get_shm_texture_formats),
    get_dmabuf_texture_formats: Some(asl_get_dmabuf_texture_formats),
    get_render_formats: Some(asl_get_render_formats),
    preferred_read_format: None,
    read_pixels: None,
    destroy: Some(asl_renderer_destroy),
    get_drm_fd: Some(asl_get_drm_fd),
    get_render_buffer_caps: Some(asl_get_render_buffer_caps),
    texture_from_buffer: Some(asl_texture_from_buffer),
    begin_buffer_pass: Some(asl_begin_buffer_pass),
    render_timer_create: None,
};

static ASL_TEXTURE_IMPL: wlr_texture_impl = wlr_texture_impl {
    update_from_buffer: Some(asl_texture_update_from_buffer),
    destroy: Some(asl_texture_destroy),
};

pub(crate) fn wl_transform_to_hwc(transform: wl_output_transform) -> u32 {
    match transform {
        WL_OUTPUT_TRANSFORM_NORMAL => ASL_TRANSFORM_NONE,
        WL_OUTPUT_TRANSFORM_90 => ASL_TRANSFORM_ROT_270,
        WL_OUTPUT_TRANSFORM_180 => ASL_TRANSFORM_ROT_180,
        WL_OUTPUT_TRANSFORM_270 => ASL_TRANSFORM_ROT_90,
        WL_OUTPUT_TRANSFORM_FLIPPED => ASL_TRANSFORM_FLIP_H,
        WL_OUTPUT_TRANSFORM_FLIPPED_90 => ASL_TRANSFORM_FLIP_V_ROT_90,
        WL_OUTPUT_TRANSFORM_FLIPPED_180 => ASL_TRANSFORM_FLIP_V,
        WL_OUTPUT_TRANSFORM_FLIPPED_270 => ASL_TRANSFORM_FLIP_H_ROT_90,
        _ => ASL_TRANSFORM_NONE,
    }
}

/// Creates an `AslRenderer` bound to `ctrl`.
///
/// # Safety
/// `ctrl` must remain valid for the lifetime of the renderer.
pub(crate) unsafe fn create_renderer(
    ctrl: *mut AslControl,
    bgra_supported: bool,
) -> *mut wlr_renderer {
    // SAFETY: zero-initialized wlroots structs are populated by `wlr_renderer_init`.
    let r = Box::new(AslRenderer {
        base: unsafe { mem::zeroed() },
        ctrl,
        drm_fd: open_render_node(),
        render_formats: unsafe { mem::zeroed() },
        dmabuf_formats: unsafe { mem::zeroed() },
        next_shm_id: 0,
        bgra_supported,
    });
    let raw = Box::into_raw(r);
    // SAFETY: `raw` stays pinned until `asl_renderer_destroy` frees it.
    unsafe {
        wlr_renderer_init(&raw mut (*raw).base, &raw const ASL_RENDERER_IMPL);
        let formats = &raw mut (*raw).render_formats;
        wlr_drm_format_set_add(formats, DRM_FORMAT_ARGB8888, DRM_MOD_INVALID);
        wlr_drm_format_set_add(formats, DRM_FORMAT_ARGB8888, DRM_MOD_LINEAR);
        wlr_drm_format_set_add(formats, DRM_FORMAT_XRGB8888, DRM_MOD_INVALID);
        wlr_drm_format_set_add(formats, DRM_FORMAT_XRGB8888, DRM_MOD_LINEAR);
        let dmabuf_formats = &raw mut (*raw).dmabuf_formats;
        for fmt in SHM_FORMATS {
            wlr_drm_format_set_add(dmabuf_formats, fmt, DRM_MOD_LINEAR);
            wlr_drm_format_set_add(dmabuf_formats, fmt, DRM_MOD_INVALID);
        }
        &raw mut (*raw).base
    }
}

/// Checks whether `renderer` was created by `create_renderer`.
///
/// # Safety
/// `renderer` must be null or a valid `wlr_renderer`.
pub(crate) unsafe fn is_asl_renderer(renderer: *mut wlr_renderer) -> bool {
    // SAFETY: caller guarantees `renderer` is null or valid.
    !renderer.is_null() && unsafe { (*renderer).impl_ == &raw const ASL_RENDERER_IMPL }
}

/// Extracts metadata from an `AslTexture`.
///
/// # Safety
/// `texture` must be null or a valid `wlr_texture`.
pub(crate) unsafe fn inspect_texture(texture: *mut wlr_texture) -> Option<TextureInfo> {
    if texture.is_null() {
        return None;
    }
    // SAFETY: checking `impl_` verifies `texture` embeds an `AslTexture`.
    unsafe {
        if (*texture).impl_ != &raw const ASL_TEXTURE_IMPL {
            return None;
        }
        let tex = container_of!(texture, AslTexture, base);
        Some(TextureInfo {
            cb_handle: (*tex).cb_handle,
            width: (*tex).base.width,
            height: (*tex).base.height,
            dmabuf_buf: if (*tex).kind == TextureKind::Dmabuf {
                (*tex).dmabuf_buf
            } else {
                ptr::null_mut()
            },
        })
    }
}

unsafe fn copy_and_upload_shm_rect(
    tex: &mut AslTexture,
    src: *const u8,
    src_stride: usize,
    mut x: i32,
    mut y: i32,
    mut w: i32,
    mut h: i32,
) -> bool {
    if x < 0 {
        w += x;
        x = 0;
    }
    if y < 0 {
        h += y;
        y = 0;
    }
    if x + w > tex.base.width as i32 {
        w = tex.base.width as i32 - x;
    }
    if y + h > tex.base.height as i32 {
        h = tex.base.height as i32 - y;
    }
    if w <= 0 || h <= 0 {
        return true;
    }

    let row_bytes = (w as usize) * 4;
    let x_bytes = (x as usize) * 4;
    let dst_stride = tex.stride as usize;
    // SAFETY: `src` is locked readable by wlroots for the full buffer; `tex.mapped` is mapped for
    // `tex.base.height * tex.stride` bytes.
    unsafe {
        if x == 0 && w as u32 == tex.base.width && src_stride == dst_stride {
            let offset = (y as usize) * dst_stride;
            ptr::copy_nonoverlapping(
                src.add(offset),
                tex.mapped.add(offset),
                (h as usize) * dst_stride,
            );
        } else {
            for row in 0..h {
                let src_off = ((y + row) as usize) * src_stride + x_bytes;
                let dst_off = ((y + row) as usize) * dst_stride + x_bytes;
                ptr::copy_nonoverlapping(src.add(src_off), tex.mapped.add(dst_off), row_bytes);
            }
        }
        (*(*tex.renderer).ctrl).shm_update(tex.shm_id, x, y, w, h, 0, tex.stride, tex.drm_format)
    }
}

unsafe extern "C" fn asl_texture_update_from_buffer(
    wlr_tex: *mut wlr_texture,
    buffer: *mut wlr_buffer,
    damage: *const pixman_region32_t,
) -> bool {
    // SAFETY: `wlr_tex` belongs to a live `AslTexture` and `buffer` is valid for this call.
    unsafe {
        let tex = &mut *container_of!(wlr_tex, AslTexture, base);
        if tex.kind != TextureKind::Shm {
            return false;
        }
        if (*buffer).width as u32 != tex.base.width || (*buffer).height as u32 != tex.base.height {
            return false;
        }
        let mut data: *mut c_void = ptr::null_mut();
        let mut format = 0u32;
        let mut stride = 0usize;
        if !wlr_buffer_begin_data_ptr_access(
            buffer,
            WLR_BUFFER_DATA_PTR_ACCESS_READ,
            &raw mut data,
            &raw mut format,
            &raw mut stride,
        ) {
            return false;
        }
        if format != tex.drm_format || data.is_null() {
            wlr_buffer_end_data_ptr_access(buffer);
            return false;
        }

        let src = data.cast::<u8>();
        let ok = if damage.is_null() {
            copy_and_upload_shm_rect(tex, src, stride, 0, 0, (*buffer).width, (*buffer).height)
        } else {
            let mut nrects: c_int = 0;
            let rects = pixman_region32_rectangles(damage.cast_mut(), &raw mut nrects);
            if nrects as usize > MAX_INDIVIDUAL_DAMAGE_RECTS {
                let ext = &*pixman_region32_extents(damage.cast_mut());
                copy_and_upload_shm_rect(
                    tex,
                    src,
                    stride,
                    ext.x1,
                    ext.y1,
                    ext.x2 - ext.x1,
                    ext.y2 - ext.y1,
                )
            } else {
                let mut all_ok = true;
                for i in 0..nrects.max(0) as usize {
                    let r = &*rects.add(i);
                    if !copy_and_upload_shm_rect(
                        tex,
                        src,
                        stride,
                        r.x1,
                        r.y1,
                        r.x2 - r.x1,
                        r.y2 - r.y1,
                    ) {
                        all_ok = false;
                        break;
                    }
                }
                all_ok
            }
        };

        wlr_buffer_end_data_ptr_access(buffer);
        ok
    }
}

unsafe extern "C" fn asl_texture_destroy(wlr_tex: *mut wlr_texture) {
    // SAFETY: `wlr_tex` is embedded in a `Box<AslTexture>`.
    unsafe {
        let raw = container_of!(wlr_tex, AslTexture, base);
        let mut tex = Box::from_raw(raw);
        match tex.kind {
            TextureKind::Shm => {
                if !tex.mapped.is_null() && tex.mapped.cast::<c_void>() != libc::MAP_FAILED {
                    libc::munmap(tex.mapped.cast(), tex.mapped_size);
                }
                close_if_valid(tex.memfd);
                if tex.shm_id != 0 {
                    (*(*tex.renderer).ctrl).shm_destroy(tex.shm_id);
                }
            }
            TextureKind::Dmabuf => {
                if !tex.dmabuf_buf.is_null() {
                    wl_list_remove(&raw mut tex.dmabuf_destroy.link);
                    tex.dmabuf_buf = ptr::null_mut();
                }
            }
        }
    }
}

unsafe extern "C" fn handle_dmabuf_buf_destroy(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is the `dmabuf_destroy` field of a live `AslTexture`.
    unsafe {
        let tex = container_of!(listener, AslTexture, dmabuf_destroy);
        wl_list_remove(&raw mut (*tex).dmabuf_destroy.link);
        (*tex).dmabuf_buf = ptr::null_mut();
    }
}

unsafe fn create_dmabuf_texture(
    r: *mut AslRenderer,
    buffer: *mut wlr_buffer,
    attribs: &wlr_dmabuf_attributes,
) -> *mut wlr_texture {
    if attribs.n_planes < 1
        || attribs.width <= 0
        || attribs.height <= 0
        || (attribs.modifier != DRM_MOD_LINEAR && attribs.modifier != DRM_MOD_INVALID)
    {
        return ptr::null_mut();
    }
    // SAFETY: `r` and `buffer` are valid pointers; `tex` is heap-pinned for wlroots.
    unsafe {
        let Some(cb_handle) = import_dmabuf_cb_handle((*r).drm_fd, attribs.fd[0]) else {
            return ptr::null_mut();
        };
        let tex = Box::new(AslTexture {
            base: mem::zeroed(),
            renderer: r,
            kind: TextureKind::Dmabuf,
            cb_handle,
            drm_format: attribs.format,
            shm_id: 0,
            memfd: -1,
            mapped: ptr::null_mut(),
            mapped_size: 0,
            stride: 0,
            dmabuf_buf: buffer,
            dmabuf_destroy: mem::zeroed(),
        });
        let raw = Box::into_raw(tex);
        wlr_texture_init(
            &raw mut (*raw).base,
            &raw mut (*r).base,
            &raw const ASL_TEXTURE_IMPL,
            attribs.width as u32,
            attribs.height as u32,
        );
        (*raw).dmabuf_destroy.notify = Some(handle_dmabuf_buf_destroy);
        wl_signal_add(
            &raw mut (*buffer).events.destroy,
            &raw mut (*raw).dmabuf_destroy,
        );
        &raw mut (*raw).base
    }
}

unsafe fn create_shm_texture(r: *mut AslRenderer, buffer: *mut wlr_buffer) -> *mut wlr_texture {
    // SAFETY: `r` and `buffer` are valid pointers provided by wlroots.
    unsafe {
        let mut data: *mut c_void = ptr::null_mut();
        let mut format = 0u32;
        let mut src_stride = 0usize;
        if !wlr_buffer_begin_data_ptr_access(
            buffer,
            WLR_BUFFER_DATA_PTR_ACCESS_READ,
            &raw mut data,
            &raw mut format,
            &raw mut src_stride,
        ) {
            return ptr::null_mut();
        }
        if data.is_null()
            || !SHM_FORMATS.contains(&format)
            || (*buffer).width <= 0
            || (*buffer).height <= 0
        {
            wlr_buffer_end_data_ptr_access(buffer);
            return ptr::null_mut();
        }

        let width = (*buffer).width as u32;
        let height = (*buffer).height as u32;
        let dst_stride = width * 4;
        let req_size = u64::from(dst_stride) * u64::from(height);
        (*r).next_shm_id = (*r).next_shm_id.wrapping_add(1);
        let shm_id = (*r).next_shm_id;

        let Some(created) =
            (*(*r).ctrl).shm_create(shm_id, width, height, format, dst_stride, req_size)
        else {
            wlr_buffer_end_data_ptr_access(buffer);
            return ptr::null_mut();
        };

        let mapped = libc::mmap(
            ptr::null_mut(),
            created.size as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            created.memfd,
            0,
        );
        if mapped == libc::MAP_FAILED {
            close_if_valid(created.memfd);
            (*(*r).ctrl).shm_destroy(shm_id);
            wlr_buffer_end_data_ptr_access(buffer);
            return ptr::null_mut();
        }

        let tex = Box::new(AslTexture {
            base: mem::zeroed(),
            renderer: r,
            kind: TextureKind::Shm,
            cb_handle: created.cb_handle,
            drm_format: format,
            shm_id,
            memfd: created.memfd,
            mapped: mapped.cast::<u8>(),
            mapped_size: created.size as usize,
            stride: dst_stride,
            dmabuf_buf: ptr::null_mut(),
            dmabuf_destroy: mem::zeroed(),
        });
        let raw = Box::into_raw(tex);
        wlr_texture_init(
            &raw mut (*raw).base,
            &raw mut (*r).base,
            &raw const ASL_TEXTURE_IMPL,
            width,
            height,
        );

        let ok = copy_and_upload_shm_rect(
            &mut *raw,
            data.cast::<u8>(),
            src_stride,
            0,
            0,
            (*buffer).width,
            (*buffer).height,
        );
        wlr_buffer_end_data_ptr_access(buffer);
        if !ok {
            wlr_texture_destroy(&raw mut (*raw).base);
            return ptr::null_mut();
        }
        &raw mut (*raw).base
    }
}

unsafe extern "C" fn asl_texture_from_buffer(
    wlr_r: *mut wlr_renderer,
    buffer: *mut wlr_buffer,
) -> *mut wlr_texture {
    // SAFETY: `wlr_r` is embedded in `AslRenderer` and `buffer` is valid for this call.
    unsafe {
        let r = container_of!(wlr_r, AslRenderer, base);
        let mut attribs: wlr_dmabuf_attributes = mem::zeroed();
        if wlr_buffer_get_dmabuf(buffer, &raw mut attribs) {
            create_dmabuf_texture(r, buffer, &attribs)
        } else {
            create_shm_texture(r, buffer)
        }
    }
}

unsafe extern "C" fn asl_begin_buffer_pass(
    _wlr_r: *mut wlr_renderer,
    buffer: *mut wlr_buffer,
    _options: *const wlr_buffer_pass_options,
) -> *mut wlr_render_pass {
    // SAFETY: `buffer` is validated by `swapchain_buffer_from_wlr`.
    unsafe { begin_render_pass(swapchain_buffer_from_wlr(buffer)) }
}

unsafe extern "C" fn asl_get_shm_texture_formats(
    _wlr_r: *mut wlr_renderer,
    len: *mut usize,
) -> *const u32 {
    // SAFETY: wlroots passes a valid `len` out-pointer.
    unsafe {
        *len = SHM_FORMATS.len();
    }
    SHM_FORMATS.as_ptr()
}

unsafe extern "C" fn asl_get_dmabuf_texture_formats(
    wlr_r: *mut wlr_renderer,
) -> *const wlr_drm_format_set {
    // SAFETY: `wlr_r` is embedded in a live `AslRenderer`.
    unsafe {
        let r = container_of!(wlr_r, AslRenderer, base);
        &raw const (*r).dmabuf_formats
    }
}

unsafe extern "C" fn asl_get_drm_fd(wlr_r: *mut wlr_renderer) -> c_int {
    // SAFETY: `wlr_r` is embedded in a live `AslRenderer`.
    unsafe {
        let r = container_of!(wlr_r, AslRenderer, base);
        (*r).drm_fd
    }
}

unsafe extern "C" fn asl_get_render_formats(wlr_r: *mut wlr_renderer) -> *const wlr_drm_format_set {
    // SAFETY: `wlr_r` is embedded in a live `AslRenderer`.
    unsafe {
        let r = container_of!(wlr_r, AslRenderer, base);
        &raw const (*r).render_formats
    }
}

unsafe extern "C" fn asl_get_render_buffer_caps(_wlr_r: *mut wlr_renderer) -> u32 {
    WLR_BUFFER_CAP_DATA_PTR
}

unsafe extern "C" fn asl_renderer_destroy(wlr_r: *mut wlr_renderer) {
    // SAFETY: `wlr_r` is embedded in a `Box<AslRenderer>`.
    unsafe {
        let raw = container_of!(wlr_r, AslRenderer, base);
        close_if_valid((*raw).drm_fd);
        wlr_drm_format_set_finish(&raw mut (*raw).dmabuf_formats);
        wlr_drm_format_set_finish(&raw mut (*raw).render_formats);
        drop(Box::from_raw(raw));
    }
}
