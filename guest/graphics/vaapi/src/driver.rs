//! Core VA-API driver state, config/surface/context lifecycle, and vtable initialization.

use crate::{
    image, picture, sys,
    v4l2::{self, V4l2Caps, V4l2Decoder, V4l2Frame},
};
use std::{
    collections::HashMap,
    ffi::{c_int, c_uint, c_void},
    sync::Mutex,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SurfState {
    Idle,
    Decoding,
    Ready,
}

pub struct Config {
    pub profile: sys::VAProfile,
    pub entrypoint: sys::VAEntrypoint,
    pub rt_format: u32,
}

pub struct Surface {
    pub width: u32,
    pub height: u32,
    pub rt_format: u32,
    pub state: SurfState,
    pub owner_ctx: Option<sys::VAContextID>,
    pub pending_pts: i64,
    pub frame: Option<V4l2Frame>,
}

pub struct Buffer {
    pub buf_type: sys::VABufferType,
    pub elem_size: u32,
    pub num_elements: u32,
    pub data: Box<[u8]>,
}

pub struct Image {
    pub buf_id: sys::VABufferID,
    pub format: sys::VAImageFormat,
    pub width: u32,
    pub height: u32,
}

pub struct Context {
    pub profile: sys::VAProfile,
    pub width: u32,
    pub height: u32,
    pub rt_format: u32,
    pub num_targets: u32,
    pub dec: Option<V4l2Decoder>,
    pub submit_gen: u32,
    pub cur_target: Option<sys::VASurfaceID>,
    pub pic_bufs: Vec<sys::VABufferID>,
    pub last_vps: Vec<u8>,
    pub last_sps: Vec<u8>,
    pub last_pps: Vec<u8>,
    pub last_def_l0: u8,
    pub last_def_l1: u8,
    pub staging: Vec<u8>,
}

pub struct DriverState {
    pub next_id: u32,
    pub configs: HashMap<sys::VAConfigID, Config>,
    pub surfaces: HashMap<sys::VASurfaceID, Surface>,
    pub contexts: HashMap<sys::VAContextID, Context>,
    pub buffers: HashMap<sys::VABufferID, Buffer>,
    pub images: HashMap<sys::VAImageID, Image>,
}

impl DriverState {
    pub fn alloc_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    pub fn release_surface_capture(&mut self, surface_id: sys::VASurfaceID) {
        let Some(s) = self.surfaces.get_mut(&surface_id) else {
            return;
        };
        let Some(frame) = s.frame.take() else {
            return;
        };
        if let Some(ctx_id) = s.owner_ctx
            && let Some(c) = self.contexts.get(&ctx_id)
            && let Some(dec) = c.dec.as_ref()
        {
            let _ = dec.requeue_capture(frame.cap_index);
        }
    }
}

pub struct Driver {
    pub caps: V4l2Caps,
    pub state: Mutex<DriverState>,
}

/// # Safety
/// `ctx` must be a valid `VADriverContextP` initialized by `va_driver_init`.
pub unsafe fn get_driver<'a>(ctx: sys::VADriverContextP) -> &'a Driver {
    // SAFETY: `ctx` and `ctx.pDriverData` were initialized in `va_driver_init` and remain valid until `vaTerminate`.
    unsafe { &*(*ctx).pDriverData.cast::<Driver>() }
}

pub fn profile_supported(c: &V4l2Caps, p: sys::VAProfile) -> bool {
    match p {
        sys::VAProfileH264ConstrainedBaseline | sys::VAProfileH264Main | sys::VAProfileH264High => {
            c.has_h264
        }
        sys::VAProfileHEVCMain => c.has_hevc,
        sys::VAProfileHEVCMain10 => c.has_hevc && c.has_p010,
        sys::VAProfileVP8Version0_3 => c.has_vp8,
        sys::VAProfileVP9Profile0 => c.has_vp9,
        sys::VAProfileVP9Profile2 => c.has_vp9 && c.has_p010,
        sys::VAProfileAV1Profile0 => c.has_av1,
        _ => false,
    }
}

pub fn profile_to_v4l2_fourcc(p: sys::VAProfile) -> u32 {
    match p {
        sys::VAProfileH264ConstrainedBaseline
        | sys::VAProfileH264Baseline
        | sys::VAProfileH264Main
        | sys::VAProfileH264High => sys::ASL_V4L2_PIX_FMT_H264,
        sys::VAProfileHEVCMain | sys::VAProfileHEVCMain10 => sys::ASL_V4L2_PIX_FMT_HEVC,
        sys::VAProfileVP8Version0_3 => sys::ASL_V4L2_PIX_FMT_VP8,
        sys::VAProfileVP9Profile0 | sys::VAProfileVP9Profile2 => sys::ASL_V4L2_PIX_FMT_VP9,
        sys::VAProfileAV1Profile0 => sys::ASL_V4L2_PIX_FMT_AV1,
        _ => 0,
    }
}

fn profile_max_dims(c: &V4l2Caps, p: sys::VAProfile) -> (u32, u32) {
    match profile_to_v4l2_fourcc(p) {
        f if f == sys::ASL_V4L2_PIX_FMT_H264 => (c.max_w_h264, c.max_h_h264),
        f if f == sys::ASL_V4L2_PIX_FMT_HEVC => (c.max_w_hevc, c.max_h_hevc),
        f if f == sys::ASL_V4L2_PIX_FMT_VP8 => (c.max_w_vp8, c.max_h_vp8),
        f if f == sys::ASL_V4L2_PIX_FMT_VP9 => (c.max_w_vp9, c.max_h_vp9),
        f if f == sys::ASL_V4L2_PIX_FMT_AV1 => (c.max_w_av1, c.max_h_av1),
        _ => (3840, 2160),
    }
}

unsafe extern "C" fn va_terminate(ctx: sys::VADriverContextP) -> sys::VAStatus {
    if ctx.is_null() {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    // SAFETY: `ctx` is non-null; if `pDriverData` is non-null it was created via `Box::into_raw` in `va_driver_init`.
    unsafe {
        let data = (*ctx).pDriverData;
        if !data.is_null() {
            drop(Box::from_raw(data.cast::<Driver>()));
            (*ctx).pDriverData = std::ptr::null_mut();
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_query_config_profiles(
    ctx: sys::VADriverContextP,
    list: *mut sys::VAProfile,
    num: *mut c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`, `list` (size >= max_profiles), and `num`.
    let d = unsafe { get_driver(ctx) };
    const ALL: [sys::VAProfile; 9] = [
        sys::VAProfileH264ConstrainedBaseline,
        sys::VAProfileH264Main,
        sys::VAProfileH264High,
        sys::VAProfileHEVCMain,
        sys::VAProfileHEVCMain10,
        sys::VAProfileVP8Version0_3,
        sys::VAProfileVP9Profile0,
        sys::VAProfileVP9Profile2,
        sys::VAProfileAV1Profile0,
    ];
    let mut n = 0usize;
    for p in ALL {
        if profile_supported(&d.caps, p) {
            // SAFETY: `list` has room for up to `max_profiles` (16 >= 9) entries.
            unsafe { *list.add(n) = p };
            n += 1;
        }
    }
    // SAFETY: `num` is a valid out-pointer from libva.
    unsafe { *num = n as c_int };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_query_config_entrypoints(
    ctx: sys::VADriverContextP,
    profile: sys::VAProfile,
    list: *mut sys::VAEntrypoint,
    num: *mut c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`, `list`, and `num`.
    let d = unsafe { get_driver(ctx) };
    if !profile_supported(&d.caps, profile) {
        // SAFETY: `num` is a valid out-pointer from libva.
        unsafe { *num = 0 };
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    // SAFETY: `list` has room for at least 1 entry and `num` is valid.
    unsafe {
        *list = sys::VAEntrypointVLD;
        *num = 1;
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_get_config_attributes(
    ctx: sys::VADriverContextP,
    profile: sys::VAProfile,
    ep: sys::VAEntrypoint,
    attribs: *mut sys::VAConfigAttrib,
    num: c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `attribs` array of `num` elements.
    let d = unsafe { get_driver(ctx) };
    if !profile_supported(&d.caps, profile) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    if ep != sys::VAEntrypointVLD {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    }
    let (max_w, max_h) = profile_max_dims(&d.caps, profile);
    let is_10bit = matches!(
        profile,
        sys::VAProfileHEVCMain10 | sys::VAProfileVP9Profile2
    );
    // SAFETY: `attribs` points to `num.max(0)` initialized `VAConfigAttrib` elements.
    let slice = unsafe { std::slice::from_raw_parts_mut(attribs, num.max(0) as usize) };
    for a in slice {
        a.value = match a.type_ {
            sys::VAConfigAttribRTFormat => {
                if is_10bit {
                    sys::VA_RT_FORMAT_YUV420_10
                } else {
                    sys::VA_RT_FORMAT_YUV420
                }
            }
            sys::VAConfigAttribMaxPictureWidth => max_w,
            sys::VAConfigAttribMaxPictureHeight => max_h,
            _ => sys::VA_ATTRIB_NOT_SUPPORTED,
        };
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_create_config(
    ctx: sys::VADriverContextP,
    profile: sys::VAProfile,
    ep: sys::VAEntrypoint,
    attribs: *mut sys::VAConfigAttrib,
    num_attribs: c_int,
    config_id: *mut sys::VAConfigID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `config_id`.
    let d = unsafe { get_driver(ctx) };
    if !profile_supported(&d.caps, profile) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    if ep != sys::VAEntrypointVLD {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    }
    let mut rt_fmt = if matches!(
        profile,
        sys::VAProfileHEVCMain10 | sys::VAProfileVP9Profile2
    ) {
        sys::VA_RT_FORMAT_YUV420_10
    } else {
        sys::VA_RT_FORMAT_YUV420
    };
    if !attribs.is_null() && num_attribs > 0 {
        // SAFETY: `attribs` points to `num_attribs` valid entries.
        let slice = unsafe { std::slice::from_raw_parts(attribs, num_attribs as usize) };
        for a in slice {
            if a.type_ == sys::VAConfigAttribRTFormat {
                rt_fmt = a.value;
            }
        }
    }
    let mut st = d.state.lock().unwrap();
    let id = st.alloc_id();
    st.configs.insert(
        id,
        Config {
            profile,
            entrypoint: ep,
            rt_format: rt_fmt,
        },
    );
    // SAFETY: `config_id` is a valid out-pointer from libva.
    unsafe { *config_id = id };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_destroy_config(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let removed = d.state.lock().unwrap().configs.remove(&config_id).is_some();
    if removed {
        sys::VA_STATUS_SUCCESS as sys::VAStatus
    } else {
        sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus
    }
}

unsafe extern "C" fn va_query_config_attributes(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
    profile: *mut sys::VAProfile,
    ep: *mut sys::VAEntrypoint,
    attribs: *mut sys::VAConfigAttrib,
    num_attribs: *mut c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let st = d.state.lock().unwrap();
    let Some(c) = st.configs.get(&config_id) else {
        return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
    };
    // SAFETY: Each optional out-pointer is checked for null before writing.
    unsafe {
        if !profile.is_null() {
            *profile = c.profile;
        }
        if !ep.is_null() {
            *ep = c.entrypoint;
        }
        if !attribs.is_null() && !num_attribs.is_null() {
            (*attribs).type_ = sys::VAConfigAttribRTFormat;
            (*attribs).value = c.rt_format;
            *num_attribs = 1;
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

fn int_surface_attrib(
    type_: sys::VASurfaceAttribType,
    flags: u32,
    val: i32,
) -> sys::VASurfaceAttrib {
    sys::VASurfaceAttrib {
        type_,
        flags,
        value: sys::VAGenericValue {
            type_: sys::VAGenericValueTypeInteger,
            value: sys::_VAGenericValue__bindgen_ty_1 { i: val },
        },
    }
}

unsafe extern "C" fn va_query_surface_attributes(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
    attribs: *mut sys::VASurfaceAttrib,
    num_attribs: *mut c_uint,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `num_attribs`.
    let d = unsafe { get_driver(ctx) };
    let (prof, is_10bit) = {
        let st = d.state.lock().unwrap();
        let Some(c) = st.configs.get(&config_id) else {
            return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
        };
        (c.profile, c.rt_format == sys::VA_RT_FORMAT_YUV420_10)
    };
    let (max_w, max_h) = profile_max_dims(&d.caps, prof);
    let out = [
        int_surface_attrib(
            sys::VASurfaceAttribPixelFormat,
            sys::VA_SURFACE_ATTRIB_GETTABLE | sys::VA_SURFACE_ATTRIB_SETTABLE,
            if is_10bit {
                sys::VA_FOURCC_P010 as i32
            } else {
                sys::VA_FOURCC_NV12 as i32
            },
        ),
        int_surface_attrib(
            sys::VASurfaceAttribMinWidth,
            sys::VA_SURFACE_ATTRIB_GETTABLE,
            16,
        ),
        int_surface_attrib(
            sys::VASurfaceAttribMaxWidth,
            sys::VA_SURFACE_ATTRIB_GETTABLE,
            max_w as i32,
        ),
        int_surface_attrib(
            sys::VASurfaceAttribMinHeight,
            sys::VA_SURFACE_ATTRIB_GETTABLE,
            16,
        ),
        int_surface_attrib(
            sys::VASurfaceAttribMaxHeight,
            sys::VA_SURFACE_ATTRIB_GETTABLE,
            max_h as i32,
        ),
        int_surface_attrib(
            sys::VASurfaceAttribMemoryType,
            sys::VA_SURFACE_ATTRIB_GETTABLE | sys::VA_SURFACE_ATTRIB_SETTABLE,
            (sys::VA_SURFACE_ATTRIB_MEM_TYPE_VA | sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2)
                as i32,
        ),
    ];
    let n = out.len() as c_uint;
    // SAFETY: `num_attribs` is a valid libva in/out pointer; when `attribs` is non-null, `*num_attribs` gives capacity.
    unsafe {
        if attribs.is_null() {
            *num_attribs = n;
            return sys::VA_STATUS_SUCCESS as sys::VAStatus;
        }
        if *num_attribs < n {
            *num_attribs = n;
            return sys::VA_STATUS_ERROR_MAX_NUM_EXCEEDED as sys::VAStatus;
        }
        std::ptr::copy_nonoverlapping(out.as_ptr(), attribs, out.len());
        *num_attribs = n;
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_create_surfaces2(
    ctx: sys::VADriverContextP,
    format: c_uint,
    width: c_uint,
    height: c_uint,
    surfaces: *mut sys::VASurfaceID,
    num_surfaces: c_uint,
    _attribs: *mut sys::VASurfaceAttrib,
    _num_attribs: c_uint,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `surfaces` array of length `num_surfaces`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    // SAFETY: `surfaces` points to `num_surfaces` writable `VASurfaceID` slots.
    let out = unsafe { std::slice::from_raw_parts_mut(surfaces, num_surfaces as usize) };
    for slot in out {
        let id = st.alloc_id();
        st.surfaces.insert(
            id,
            Surface {
                width,
                height,
                rt_format: format,
                state: SurfState::Idle,
                owner_ctx: None,
                pending_pts: 0,
                frame: None,
            },
        );
        *slot = id;
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_create_surfaces(
    ctx: sys::VADriverContextP,
    w: c_int,
    h: c_int,
    format: c_int,
    num_surfaces: c_int,
    surfaces: *mut sys::VASurfaceID,
) -> sys::VAStatus {
    // SAFETY: Forwarding validated parameters to `va_create_surfaces2`.
    unsafe {
        va_create_surfaces2(
            ctx,
            format as c_uint,
            w as c_uint,
            h as c_uint,
            surfaces,
            num_surfaces.max(0) as c_uint,
            std::ptr::null_mut(),
            0,
        )
    }
}

unsafe extern "C" fn va_destroy_surfaces(
    ctx: sys::VADriverContextP,
    list: *mut sys::VASurfaceID,
    num: c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `list` of `num` surface IDs.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    // SAFETY: `list` points to `num.max(0)` surface IDs.
    let ids = unsafe { std::slice::from_raw_parts(list, num.max(0) as usize) };
    for &id in ids {
        st.release_surface_capture(id);
        st.surfaces.remove(&id);
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_create_context(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
    w: c_int,
    h: c_int,
    _flag: c_int,
    _render_targets: *mut sys::VASurfaceID,
    num_targets: c_int,
    context: *mut sys::VAContextID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx` and `context`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    let Some(cfg) = st.configs.get(&config_id) else {
        return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
    };
    let (profile, rt_format) = (cfg.profile, cfg.rt_format);
    let id = st.alloc_id();
    st.contexts.insert(
        id,
        Context {
            profile,
            width: w.max(0) as u32,
            height: h.max(0) as u32,
            rt_format,
            num_targets: if num_targets > 0 {
                num_targets as u32
            } else {
                28
            },
            dec: None,
            submit_gen: 0,
            cur_target: None,
            pic_bufs: Vec::new(),
            last_vps: Vec::new(),
            last_sps: Vec::new(),
            last_pps: Vec::new(),
            last_def_l0: 0,
            last_def_l1: 0,
            staging: Vec::new(),
        },
    );
    // SAFETY: `context` is a valid out-pointer from libva.
    unsafe { *context = id };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_destroy_context(
    ctx: sys::VADriverContextP,
    context_id: sys::VAContextID,
) -> sys::VAStatus {
    // SAFETY: Caller passes valid `ctx`.
    let d = unsafe { get_driver(ctx) };
    let mut st = d.state.lock().unwrap();
    if st.contexts.remove(&context_id).is_none() {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    }
    for s in st.surfaces.values_mut() {
        if s.owner_ctx == Some(context_id) {
            s.frame = None;
            s.owner_ctx = None;
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_query_subpicture_formats(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VAImageFormat,
    _flags: *mut c_uint,
    num: *mut c_uint,
) -> sys::VAStatus {
    // SAFETY: `num` is a valid out-pointer from libva.
    unsafe { *num = 0 };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_query_display_attributes(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VADisplayAttribute,
    num: *mut c_int,
) -> sys::VAStatus {
    // SAFETY: `num` is a valid out-pointer from libva.
    unsafe { *num = 0 };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_get_display_attributes(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VADisplayAttribute,
    _num: c_int,
) -> sys::VAStatus {
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_set_display_attributes(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VADisplayAttribute,
    _num: c_int,
) -> sys::VAStatus {
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

/// # Safety
/// `ctx` must be a valid `VADriverContextP` passed by `libva` during driver initialization.
pub unsafe fn va_driver_init(ctx: sys::VADriverContextP) -> sys::VAStatus {
    if ctx.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    }
    // SAFETY: `ctx` is non-null and initialized by libva.
    let ctx_ref = unsafe { &mut *ctx };
    if ctx_ref.vtable.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    }
    let Some(caps) = v4l2::probe_caps() else {
        return sys::VA_STATUS_ERROR_OPERATION_FAILED as sys::VAStatus;
    };
    let drv = Box::new(Driver {
        caps,
        state: Mutex::new(DriverState {
            next_id: 100,
            configs: HashMap::new(),
            surfaces: HashMap::new(),
            contexts: HashMap::new(),
            buffers: HashMap::new(),
            images: HashMap::new(),
        }),
    });

    ctx_ref.version_major = sys::VA_MAJOR_VERSION as c_int;
    ctx_ref.version_minor = sys::VA_MINOR_VERSION as c_int;
    ctx_ref.max_profiles = 16;
    ctx_ref.max_entrypoints = 2;
    ctx_ref.max_attributes = 8;
    ctx_ref.max_image_formats = 4;
    ctx_ref.max_subpic_formats = 1;
    ctx_ref.max_display_attributes = 1;
    ctx_ref.str_vendor = c"ASL Hardware Video Decoder (V4L2 M2M)".as_ptr();
    ctx_ref.pDriverData = Box::into_raw(drv).cast::<c_void>();

    // SAFETY: `ctx_ref.vtable` was verified non-null above.
    let v = unsafe { &mut *ctx_ref.vtable };
    v.vaTerminate = Some(va_terminate);
    v.vaQueryConfigProfiles = Some(va_query_config_profiles);
    v.vaQueryConfigEntrypoints = Some(va_query_config_entrypoints);
    v.vaGetConfigAttributes = Some(va_get_config_attributes);
    v.vaCreateConfig = Some(va_create_config);
    v.vaDestroyConfig = Some(va_destroy_config);
    v.vaQueryConfigAttributes = Some(va_query_config_attributes);
    v.vaCreateSurfaces = Some(va_create_surfaces);
    v.vaCreateSurfaces2 = Some(va_create_surfaces2);
    v.vaDestroySurfaces = Some(va_destroy_surfaces);
    v.vaQuerySurfaceAttributes = Some(va_query_surface_attributes);
    v.vaCreateContext = Some(va_create_context);
    v.vaDestroyContext = Some(va_destroy_context);
    v.vaCreateBuffer = Some(image::va_create_buffer);
    v.vaBufferSetNumElements = Some(image::va_buffer_set_num_elements);
    v.vaMapBuffer = Some(image::va_map_buffer);
    v.vaUnmapBuffer = Some(image::va_unmap_buffer);
    v.vaDestroyBuffer = Some(image::va_destroy_buffer);
    v.vaBufferInfo = Some(image::va_buffer_info);
    v.vaBeginPicture = Some(picture::va_begin_picture);
    v.vaRenderPicture = Some(picture::va_render_picture);
    v.vaEndPicture = Some(picture::va_end_picture);
    v.vaSyncSurface = Some(picture::va_sync_surface);
    v.vaSyncSurface2 = Some(picture::va_sync_surface2);
    v.vaQuerySurfaceStatus = Some(picture::va_query_surface_status);
    v.vaQuerySurfaceError = Some(image::va_query_surface_error);
    v.vaPutSurface = Some(image::va_put_surface);
    v.vaExportSurfaceHandle = Some(picture::va_export_surface_handle);
    v.vaQueryImageFormats = Some(image::va_query_image_formats);
    v.vaCreateImage = Some(image::va_create_image);
    v.vaDeriveImage = Some(image::va_derive_image);
    v.vaDestroyImage = Some(image::va_destroy_image);
    v.vaSetImagePalette = Some(image::va_set_image_palette);
    v.vaGetImage = Some(image::va_get_image);
    v.vaPutImage = Some(image::va_put_image);
    v.vaQuerySubpictureFormats = Some(va_query_subpicture_formats);
    v.vaCreateSubpicture = Some(image::va_create_subpicture);
    v.vaDestroySubpicture = Some(image::va_destroy_subpicture);
    v.vaSetSubpictureImage = Some(image::va_set_subpicture_image);
    v.vaSetSubpictureChromakey = Some(image::va_set_subpicture_chromakey);
    v.vaSetSubpictureGlobalAlpha = Some(image::va_set_subpicture_global_alpha);
    v.vaAssociateSubpicture = Some(image::va_associate_subpicture);
    v.vaDeassociateSubpicture = Some(image::va_deassociate_subpicture);
    v.vaQueryDisplayAttributes = Some(va_query_display_attributes);
    v.vaGetDisplayAttributes = Some(va_get_display_attributes);
    v.vaSetDisplayAttributes = Some(va_set_display_attributes);
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
