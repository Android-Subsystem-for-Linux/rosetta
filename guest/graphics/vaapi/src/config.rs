//! VA-API profile capability queries, `VAConfigID` lifecycle, and surface/display attributes.

use crate::{
    driver::{Config, get_driver},
    sys,
    v4l2::{Codec, V4l2Caps},
};
use std::ffi::{c_float, c_int, c_short, c_uint, c_ushort};

fn profile_codec(p: sys::VAProfile) -> Option<Codec> {
    match p {
        sys::VAProfileH264ConstrainedBaseline
        | sys::VAProfileH264Baseline
        | sys::VAProfileH264Main
        | sys::VAProfileH264High => Some(Codec::H264),
        sys::VAProfileHEVCMain | sys::VAProfileHEVCMain10 => Some(Codec::Hevc),
        sys::VAProfileVP8Version0_3 => Some(Codec::Vp8),
        sys::VAProfileVP9Profile0 | sys::VAProfileVP9Profile2 => Some(Codec::Vp9),
        sys::VAProfileAV1Profile0 => Some(Codec::Av1),
        _ => None,
    }
}

pub(crate) fn profile_supported(c: &V4l2Caps, p: sys::VAProfile) -> bool {
    match p {
        sys::VAProfileH264ConstrainedBaseline | sys::VAProfileH264Main | sys::VAProfileH264High => {
            c.has(Codec::H264)
        }
        sys::VAProfileHEVCMain => c.has(Codec::Hevc),
        sys::VAProfileHEVCMain10 => c.has(Codec::Hevc) && c.has_p010,
        sys::VAProfileVP8Version0_3 => c.has(Codec::Vp8),
        sys::VAProfileVP9Profile0 => c.has(Codec::Vp9),
        sys::VAProfileVP9Profile2 => c.has(Codec::Vp9) && c.has_p010,
        sys::VAProfileAV1Profile0 => c.has(Codec::Av1),
        _ => false,
    }
}

pub(crate) fn profile_to_v4l2_fourcc(p: sys::VAProfile) -> u32 {
    match profile_codec(p) {
        Some(Codec::H264) => sys::ASL_V4L2_PIX_FMT_H264,
        Some(Codec::Hevc) => sys::ASL_V4L2_PIX_FMT_HEVC,
        Some(Codec::Vp8) => sys::ASL_V4L2_PIX_FMT_VP8,
        Some(Codec::Vp9) => sys::ASL_V4L2_PIX_FMT_VP9,
        Some(Codec::Av1) => sys::ASL_V4L2_PIX_FMT_AV1,
        None => 0,
    }
}

fn profile_max_dims(c: &V4l2Caps, p: sys::VAProfile) -> (u32, u32) {
    profile_codec(p).map_or((3840, 2160), |codec| c.max_dims(codec))
}

pub(crate) unsafe extern "C" fn va_query_config_profiles(
    ctx: sys::VADriverContextP,
    list: *mut sys::VAProfile,
    num: *mut c_int,
) -> sys::VAStatus {
    if list.is_null() || num.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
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
    // SAFETY: `num` was checked non-null.
    unsafe { *num = n as c_int };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_query_config_entrypoints(
    ctx: sys::VADriverContextP,
    profile: sys::VAProfile,
    list: *mut sys::VAEntrypoint,
    num: *mut c_int,
) -> sys::VAStatus {
    if list.is_null() || num.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if !profile_supported(&d.caps, profile) {
        // SAFETY: `num` was checked non-null.
        unsafe { *num = 0 };
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    // SAFETY: `list` has room for at least 1 entry and `num` is non-null.
    unsafe {
        *list = sys::VAEntrypointVLD;
        *num = 1;
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_get_config_attributes(
    ctx: sys::VADriverContextP,
    profile: sys::VAProfile,
    ep: sys::VAEntrypoint,
    attribs: *mut sys::VAConfigAttrib,
    num: c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if !profile_supported(&d.caps, profile) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    if ep != sys::VAEntrypointVLD {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    }
    if attribs.is_null() || num <= 0 {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    let (max_w, max_h) = profile_max_dims(&d.caps, profile);
    let is_10bit = matches!(
        profile,
        sys::VAProfileHEVCMain10 | sys::VAProfileVP9Profile2
    );
    // SAFETY: `attribs` is non-null and points to `num` initialized `VAConfigAttrib` elements.
    let slice = unsafe { std::slice::from_raw_parts_mut(attribs, num as usize) };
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

pub(crate) unsafe extern "C" fn va_create_config(
    ctx: sys::VADriverContextP,
    profile: sys::VAProfile,
    ep: sys::VAEntrypoint,
    attribs: *mut sys::VAConfigAttrib,
    num_attribs: c_int,
    config_id: *mut sys::VAConfigID,
) -> sys::VAStatus {
    if config_id.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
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
    let mut st = d.lock_state();
    let id = st.alloc_id();
    st.configs.insert(
        id,
        Config {
            profile,
            entrypoint: ep,
            rt_format: rt_fmt,
        },
    );
    // SAFETY: `config_id` was checked non-null.
    unsafe { *config_id = id };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_destroy_config(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if d.lock_state().configs.remove(&config_id).is_some() {
        sys::VA_STATUS_SUCCESS as sys::VAStatus
    } else {
        sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus
    }
}

pub(crate) unsafe extern "C" fn va_query_config_attributes(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
    profile: *mut sys::VAProfile,
    ep: *mut sys::VAEntrypoint,
    attribs: *mut sys::VAConfigAttrib,
    num_attribs: *mut c_int,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let st = d.lock_state();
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

pub(crate) unsafe extern "C" fn va_query_surface_attributes(
    ctx: sys::VADriverContextP,
    config_id: sys::VAConfigID,
    attribs: *mut sys::VASurfaceAttrib,
    num_attribs: *mut c_uint,
) -> sys::VAStatus {
    if num_attribs.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let (prof, is_10bit) = {
        let st = d.lock_state();
        let Some(c) = st.configs.get(&config_id) else {
            return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
        };
        (c.profile, c.rt_format == sys::VA_RT_FORMAT_YUV420_10)
    };
    let (max_w, max_h) = profile_max_dims(&d.caps, prof);
    let fourcc = if is_10bit {
        sys::VA_FOURCC_P010 as i32
    } else {
        sys::VA_FOURCC_NV12 as i32
    };
    let get_set = sys::VA_SURFACE_ATTRIB_GETTABLE | sys::VA_SURFACE_ATTRIB_SETTABLE;
    let get_only = sys::VA_SURFACE_ATTRIB_GETTABLE;
    let mem_types =
        (sys::VA_SURFACE_ATTRIB_MEM_TYPE_VA | sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2) as i32;
    let out = [
        int_surface_attrib(sys::VASurfaceAttribPixelFormat, get_set, fourcc),
        int_surface_attrib(sys::VASurfaceAttribMinWidth, get_only, 16),
        int_surface_attrib(sys::VASurfaceAttribMaxWidth, get_only, max_w as i32),
        int_surface_attrib(sys::VASurfaceAttribMinHeight, get_only, 16),
        int_surface_attrib(sys::VASurfaceAttribMaxHeight, get_only, max_h as i32),
        int_surface_attrib(sys::VASurfaceAttribMemoryType, get_set, mem_types),
    ];
    let n = out.len() as c_uint;
    // SAFETY: `num_attribs` was checked non-null; when `attribs` is non-null, `*num_attribs` gives capacity.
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

pub(crate) unsafe extern "C" fn va_query_subpicture_formats(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VAImageFormat,
    _flags: *mut c_uint,
    num: *mut c_uint,
) -> sys::VAStatus {
    if !num.is_null() {
        // SAFETY: `num` was checked non-null.
        unsafe { *num = 0 };
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_create_subpicture(
    _ctx: sys::VADriverContextP,
    _image: sys::VAImageID,
    _subpicture: *mut sys::VASubpictureID,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_destroy_subpicture(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_set_subpicture_image(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _image: sys::VAImageID,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_set_subpicture_chromakey(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _cmin: c_uint,
    _cmax: c_uint,
    _cmask: c_uint,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_set_subpicture_global_alpha(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _global_alpha: c_float,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_associate_subpicture(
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

pub(crate) unsafe extern "C" fn va_deassociate_subpicture(
    _ctx: sys::VADriverContextP,
    _subpicture: sys::VASubpictureID,
    _targets: *mut sys::VASurfaceID,
    _num_targets: c_int,
) -> sys::VAStatus {
    sys::VA_STATUS_ERROR_UNIMPLEMENTED as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_query_display_attributes(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VADisplayAttribute,
    num: *mut c_int,
) -> sys::VAStatus {
    if !num.is_null() {
        // SAFETY: `num` was checked non-null.
        unsafe { *num = 0 };
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_get_display_attributes(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VADisplayAttribute,
    _num: c_int,
) -> sys::VAStatus {
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

pub(crate) unsafe extern "C" fn va_set_display_attributes(
    _ctx: sys::VADriverContextP,
    _list: *mut sys::VADisplayAttribute,
    _num: c_int,
) -> sys::VAStatus {
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
