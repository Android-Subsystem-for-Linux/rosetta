//! VA-API profile/entrypoint capability queries, `VAConfigID` lifecycle, and surface attributes.

use crate::{
    caps::{
        Codec, CodecEntrypoint, CodecProfile, ConfigAttribQuery, ConfigAttribVal,
        resolve_config_attrib,
    },
    driver::{Config, get_driver},
    sys,
};
use std::ffi::{c_float, c_int, c_short, c_uint, c_ushort};

pub(crate) fn va_profile_to_codec_profile(p: sys::VAProfile) -> Option<CodecProfile> {
    match p {
        sys::VAProfileH264ConstrainedBaseline => Some(CodecProfile::H264ConstrainedBaseline),
        sys::VAProfileH264Baseline => Some(CodecProfile::H264Baseline),
        sys::VAProfileH264Main => Some(CodecProfile::H264Main),
        sys::VAProfileH264High => Some(CodecProfile::H264High),
        sys::VAProfileHEVCMain => Some(CodecProfile::HevcMain),
        sys::VAProfileHEVCMain10 => Some(CodecProfile::HevcMain10),
        sys::VAProfileVP8Version0_3 => Some(CodecProfile::Vp8),
        sys::VAProfileVP9Profile0 => Some(CodecProfile::Vp9Profile0),
        sys::VAProfileVP9Profile2 => Some(CodecProfile::Vp9Profile2),
        sys::VAProfileAV1Profile0 => Some(CodecProfile::Av1Profile0),
        _ => None,
    }
}

fn codec_profile_to_va(p: CodecProfile) -> sys::VAProfile {
    match p {
        CodecProfile::H264ConstrainedBaseline => sys::VAProfileH264ConstrainedBaseline,
        CodecProfile::H264Baseline => sys::VAProfileH264Baseline,
        CodecProfile::H264Main => sys::VAProfileH264Main,
        CodecProfile::H264High => sys::VAProfileH264High,
        CodecProfile::HevcMain => sys::VAProfileHEVCMain,
        CodecProfile::HevcMain10 => sys::VAProfileHEVCMain10,
        CodecProfile::Vp8 => sys::VAProfileVP8Version0_3,
        CodecProfile::Vp9Profile0 => sys::VAProfileVP9Profile0,
        CodecProfile::Vp9Profile2 => sys::VAProfileVP9Profile2,
        CodecProfile::Av1Profile0 => sys::VAProfileAV1Profile0,
    }
}

pub(crate) fn va_entrypoint_to_codec(ep: sys::VAEntrypoint) -> Option<CodecEntrypoint> {
    match ep {
        sys::VAEntrypointVLD => Some(CodecEntrypoint::Decode),
        sys::VAEntrypointEncSlice => Some(CodecEntrypoint::EncodeSlice),
        sys::VAEntrypointEncSliceLP => Some(CodecEntrypoint::EncodeSliceLp),
        _ => None,
    }
}

fn codec_entrypoint_to_va(ep: CodecEntrypoint) -> sys::VAEntrypoint {
    match ep {
        CodecEntrypoint::Decode => sys::VAEntrypointVLD,
        CodecEntrypoint::EncodeSlice => sys::VAEntrypointEncSlice,
        CodecEntrypoint::EncodeSliceLp => sys::VAEntrypointEncSliceLP,
    }
}

pub(crate) fn is_encode_entrypoint(ep: sys::VAEntrypoint) -> bool {
    va_entrypoint_to_codec(ep).is_some_and(CodecEntrypoint::is_encode)
}

pub(crate) fn profile_to_v4l2_fourcc(p: sys::VAProfile) -> u32 {
    match va_profile_to_codec_profile(p).map(CodecProfile::codec) {
        Some(Codec::H264) => sys::ASL_V4L2_PIX_FMT_H264,
        Some(Codec::Hevc) => sys::ASL_V4L2_PIX_FMT_HEVC,
        Some(Codec::Vp8) => sys::ASL_V4L2_PIX_FMT_VP8,
        Some(Codec::Vp9) => sys::ASL_V4L2_PIX_FMT_VP9,
        Some(Codec::Av1) => sys::ASL_V4L2_PIX_FMT_AV1,
        None => 0,
    }
}

fn map_attrib_query(ty: sys::VAConfigAttribType) -> ConfigAttribQuery {
    match ty {
        sys::VAConfigAttribRTFormat => ConfigAttribQuery::RtFormat,
        sys::VAConfigAttribRateControl => ConfigAttribQuery::RateControl,
        sys::VAConfigAttribEncPackedHeaders => ConfigAttribQuery::EncPackedHeaders,
        sys::VAConfigAttribEncMaxRefFrames => ConfigAttribQuery::EncMaxRefFrames,
        sys::VAConfigAttribEncMaxSlices => ConfigAttribQuery::EncMaxSlices,
        sys::VAConfigAttribEncInterlaced => ConfigAttribQuery::EncInterlaced,
        sys::VAConfigAttribEncSliceStructure => ConfigAttribQuery::EncSliceStructure,
        sys::VAConfigAttribMaxPictureWidth => ConfigAttribQuery::MaxPictureWidth,
        sys::VAConfigAttribMaxPictureHeight => ConfigAttribQuery::MaxPictureHeight,
        _ => ConfigAttribQuery::Unsupported,
    }
}

fn map_attrib_val(val: ConfigAttribVal) -> u32 {
    match val {
        ConfigAttribVal::RtFormatYuv420 => sys::VA_RT_FORMAT_YUV420,
        ConfigAttribVal::RtFormatYuv420_10 => sys::VA_RT_FORMAT_YUV420_10,
        ConfigAttribVal::RateControlCbrVbr => sys::VA_RC_CBR | sys::VA_RC_VBR,
        ConfigAttribVal::EncPackedHeaderNone => sys::VA_ENC_PACKED_HEADER_NONE,
        ConfigAttribVal::EncMaxRefFramesL0Only(n) | ConfigAttribVal::EncMaxSlices(n) => n,
        ConfigAttribVal::EncInterlacedNone => sys::VA_ENC_INTERLACED_NONE,
        ConfigAttribVal::EncSliceStructureArbitraryRows => {
            sys::VA_ENC_SLICE_STRUCTURE_ARBITRARY_ROWS
        }
        ConfigAttribVal::U32(v) => v,
        ConfigAttribVal::NotSupported => sys::VA_ATTRIB_NOT_SUPPORTED,
    }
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
    let mut n = 0usize;
    for p in CodecProfile::ALL_ENUMERABLE {
        if d.caps.supports_profile(p) {
            // SAFETY: `list` has room for up to `max_profiles` (16 >= 9) entries.
            unsafe { *list.add(n) = codec_profile_to_va(p) };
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
    let Some(prof) = va_profile_to_codec_profile(profile) else {
        // SAFETY: `num` was checked non-null.
        unsafe { *num = 0 };
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    };
    if !d.caps.supports_profile(prof) {
        // SAFETY: `num` was checked non-null.
        unsafe { *num = 0 };
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    let (eps, count) = d.caps.entrypoints_for(prof);
    for (idx, &ep) in eps[..count].iter().enumerate() {
        // SAFETY: `list` has room for up to `max_entrypoints` (4 >= 3) entries.
        unsafe { *list.add(idx) = codec_entrypoint_to_va(ep) };
    }
    // SAFETY: `num` was checked non-null.
    unsafe { *num = count as c_int };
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
    let Some(prof) = va_profile_to_codec_profile(profile) else {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    };
    if !d.caps.supports_profile(prof) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    let Some(cep) = va_entrypoint_to_codec(ep) else {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    };
    if !d.caps.supports_entrypoint(prof, cep) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    }
    if attribs.is_null() || num <= 0 {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    // SAFETY: `attribs` is non-null and points to `num` initialized `VAConfigAttrib` elements.
    let slice = unsafe { std::slice::from_raw_parts_mut(attribs, num as usize) };
    for a in slice {
        let val = resolve_config_attrib(&d.caps, prof, cep, map_attrib_query(a.type_));
        a.value = map_attrib_val(val);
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
    let Some(prof) = va_profile_to_codec_profile(profile) else {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    };
    if !d.caps.supports_profile(prof) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_PROFILE as sys::VAStatus;
    }
    let Some(cep) = va_entrypoint_to_codec(ep) else {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    };
    if !d.caps.supports_entrypoint(prof, cep) {
        return sys::VA_STATUS_ERROR_UNSUPPORTED_ENTRYPOINT as sys::VAStatus;
    }
    let mut rt_fmt = if !cep.is_encode() && prof.is_10bit() {
        sys::VA_RT_FORMAT_YUV420_10
    } else {
        sys::VA_RT_FORMAT_YUV420
    };
    let mut rc_mode = sys::VA_RC_VBR;
    if !attribs.is_null() && num_attribs > 0 {
        // SAFETY: `attribs` points to `num_attribs` valid entries.
        let slice = unsafe { std::slice::from_raw_parts(attribs, num_attribs as usize) };
        for a in slice {
            if a.type_ == sys::VAConfigAttribRTFormat {
                rt_fmt = a.value;
            } else if a.type_ == sys::VAConfigAttribRateControl && cep.is_encode() {
                if (a.value & (sys::VA_RC_CBR | sys::VA_RC_VBR)) == 0 {
                    return sys::VA_STATUS_ERROR_INVALID_VALUE as sys::VAStatus;
                }
                rc_mode = if (a.value & sys::VA_RC_CBR) != 0 && (a.value & sys::VA_RC_VBR) == 0 {
                    sys::VA_RC_CBR
                } else {
                    sys::VA_RC_VBR
                };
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
            rc_mode,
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
    // SAFETY: Each optional out-pointer is checked for null; `attribs` has room for `max_attributes` (16).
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
            if is_encode_entrypoint(c.entrypoint) {
                (*attribs.add(1)).type_ = sys::VAConfigAttribRateControl;
                (*attribs.add(1)).value = c.rc_mode;
                *num_attribs = 2;
            } else {
                *num_attribs = 1;
            }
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

fn build_surface_attribs(
    caps: &crate::caps::DriverCaps,
    prof: CodecProfile,
    ep: CodecEntrypoint,
    is_10bit: bool,
) -> Vec<sys::VASurfaceAttrib> {
    let (max_w, max_h) = caps.max_dims_for(prof, ep);
    let get_set = sys::VA_SURFACE_ATTRIB_GETTABLE | sys::VA_SURFACE_ATTRIB_SETTABLE;
    let get_only = sys::VA_SURFACE_ATTRIB_GETTABLE;
    let mem_types = (sys::VA_SURFACE_ATTRIB_MEM_TYPE_VA
        | sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME
        | sys::VA_SURFACE_ATTRIB_MEM_TYPE_DRM_PRIME_2) as i32;

    let mut out = Vec::with_capacity(12);
    if ep.is_encode() {
        out.push(int_surface_attrib(
            sys::VASurfaceAttribPixelFormat,
            get_set,
            sys::VA_FOURCC_NV12 as i32,
        ));
        for (supported, fourcc) in [
            (
                caps.enc.inputs.abgr32 || !caps.enc.any(),
                sys::VA_FOURCC_BGRA,
            ),
            (
                caps.enc.inputs.xbgr32 || !caps.enc.any(),
                sys::VA_FOURCC_BGRX,
            ),
            (caps.enc.inputs.rgba32, sys::VA_FOURCC_RGBA),
            (caps.enc.inputs.rgbx32, sys::VA_FOURCC_RGBX),
            (caps.enc.inputs.argb32, sys::VA_FOURCC_ARGB),
            (caps.enc.inputs.xrgb32, sys::VA_FOURCC_XRGB),
        ] {
            if supported {
                out.push(int_surface_attrib(
                    sys::VASurfaceAttribPixelFormat,
                    get_set,
                    fourcc as i32,
                ));
            }
        }
    } else {
        let fourcc = if is_10bit {
            sys::VA_FOURCC_P010
        } else {
            sys::VA_FOURCC_NV12
        };
        out.push(int_surface_attrib(
            sys::VASurfaceAttribPixelFormat,
            get_set,
            fourcc as i32,
        ));
    }
    out.push(int_surface_attrib(
        sys::VASurfaceAttribMinWidth,
        get_only,
        16,
    ));
    out.push(int_surface_attrib(
        sys::VASurfaceAttribMaxWidth,
        get_only,
        max_w as i32,
    ));
    out.push(int_surface_attrib(
        sys::VASurfaceAttribMinHeight,
        get_only,
        16,
    ));
    out.push(int_surface_attrib(
        sys::VASurfaceAttribMaxHeight,
        get_only,
        max_h as i32,
    ));
    out.push(int_surface_attrib(
        sys::VASurfaceAttribMemoryType,
        get_set,
        mem_types,
    ));
    out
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
    let (prof, ep, is_10bit) = {
        let st = d.lock_state();
        let Some(c) = st.configs.get(&config_id) else {
            return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
        };
        let Some(p) = va_profile_to_codec_profile(c.profile) else {
            return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
        };
        let Some(e) = va_entrypoint_to_codec(c.entrypoint) else {
            return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
        };
        (p, e, c.rt_format == sys::VA_RT_FORMAT_YUV420_10)
    };
    let out = build_surface_attribs(&d.caps, prof, ep, is_10bit);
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
