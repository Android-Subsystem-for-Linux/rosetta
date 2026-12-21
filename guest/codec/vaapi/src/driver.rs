//! Core VA-API driver state, context lifecycle, and vtable initialization.

use crate::{
    buffer,
    caps::{Codec, DriverCaps},
    config,
    encode_params::{CodedSegmentDescriptor, EncSessionParams},
    image, picture, surface, sys,
    v4l2::{self, V4l2DecoderHandle, V4l2Frame, zeroed},
    v4l2_enc::V4l2EncoderHandle,
};
use asl_foundation::sync::MutexUnpoisonExt;
use rustix::fd::OwnedFd;
use std::{
    collections::{HashMap, VecDeque},
    ffi::{c_int, c_void},
    ptr,
    sync::{Arc, Mutex, MutexGuard},
};

const _: () = assert!(std::mem::offset_of!(sys::VACodedBufferSegment, size) == 0);
const _: () = assert!(std::mem::offset_of!(sys::VACodedBufferSegment, bit_offset) == 4);
const _: () = assert!(std::mem::offset_of!(sys::VACodedBufferSegment, status) == 8);
const _: () = assert!(std::mem::offset_of!(sys::VACodedBufferSegment, buf) == 16);
const _: () = assert!(std::mem::offset_of!(sys::VACodedBufferSegment, next) == 24);

pub(crate) struct ExternalSurface {
    pub fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub va_fourcc: u32,
    pub v4l2_fourcc: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub offset_y: u32,
    pub uv_offset: u32,
    pub size: u32,
    pub drm_modifier: u64,
}

#[derive(Clone)]
pub(crate) struct CpuSurface {
    pub width: u32,
    pub height: u32,
    pub va_fourcc: u32,
    pub v4l2_fourcc: u32,
    pub stride_y: u32,
    pub stride_uv: u32,
    pub uv_offset: u32,
    pub data: Vec<u8>,
}

#[derive(Clone)]
pub(crate) enum SurfState {
    Idle {
        owner_ctx: Option<sys::VAContextID>,
    },
    Decoding {
        owner_ctx: sys::VAContextID,
        pts: i64,
    },
    Ready {
        owner_ctx: sys::VAContextID,
        frame: V4l2Frame,
    },
    External(Arc<ExternalSurface>),
    CpuUploaded(Arc<CpuSurface>),
}

#[derive(Clone, Copy)]
pub(crate) struct EncodePin {
    pub dec_ctx: sys::VAContextID,
    pub frame: V4l2Frame,
}

pub(crate) struct Config {
    pub profile: sys::VAProfile,
    pub entrypoint: sys::VAEntrypoint,
    pub rt_format: u32,
    pub rc_mode: u32,
}

pub(crate) struct Surface {
    pub width: u32,
    pub height: u32,
    pub rt_format: u32,
    pub state: SurfState,
}

impl Surface {
    pub(crate) fn owner_ctx(&self) -> Option<sys::VAContextID> {
        match self.state {
            SurfState::Idle { owner_ctx } => owner_ctx,
            SurfState::Decoding { owner_ctx, .. } | SurfState::Ready { owner_ctx, .. } => {
                Some(owner_ctx)
            }
            SurfState::External(_) | SurfState::CpuUploaded(_) => None,
        }
    }
}

pub(crate) struct CapturePin {
    pub count: u32,
    pub deferred_requeue: bool,
}

/// Heap-pinned `VACodedBufferSegment` + backing Annex-B bitstream owned by a `VAEncCodedBufferType`
/// buffer so both pointers stay valid across `DriverState::buffers` map resizes until destroyed.
pub(crate) struct CodedBuffer {
    segment: Box<sys::VACodedBufferSegment>,
    bitstream: Box<[u8]>,
}

// SAFETY: `segment.buf` points exclusively into `self.bitstream` (or null), `segment.next` is
// null, and access is synchronized through `Driver::state`.
unsafe impl Send for CodedBuffer {}

impl CodedBuffer {
    pub(crate) fn new() -> Self {
        let mut segment: Box<sys::VACodedBufferSegment> = Box::new(zeroed());
        segment.buf = ptr::null_mut();
        segment.next = ptr::null_mut();
        Self {
            segment,
            bitstream: Box::new([]),
        }
    }

    pub(crate) fn set_encoded(&mut self, codec: Codec, data: Vec<u8>) {
        let desc = CodedSegmentDescriptor::from_bitstream(codec, &data);
        self.bitstream = data.into_boxed_slice();
        let seg = self.segment.as_mut();
        *seg = zeroed();
        seg.size = desc.size;
        seg.bit_offset = desc.bit_offset;
        seg.status = if desc.single_nalu {
            sys::VA_CODED_BUF_STATUS_SINGLE_NALU
        } else {
            0
        };
        seg.buf = if self.bitstream.is_empty() {
            ptr::null_mut()
        } else {
            self.bitstream.as_mut_ptr().cast::<c_void>()
        };
        seg.next = ptr::null_mut();
    }

    pub(crate) fn segment_ptr(&mut self) -> *mut c_void {
        ptr::from_mut(self.segment.as_mut()).cast::<c_void>()
    }
}

pub(crate) struct Buffer {
    pub buf_type: sys::VABufferType,
    pub elem_size: u32,
    pub num_elements: u32,
    pub data: Box<[u8]>,
    pub coded: Option<CodedBuffer>,
}

pub(crate) struct Image {
    pub buf_id: sys::VABufferID,
    pub format: sys::VAImageFormat,
    pub width: u32,
    pub height: u32,
}

pub(crate) struct Context {
    pub profile: sys::VAProfile,
    pub entrypoint: sys::VAEntrypoint,
    pub width: u32,
    pub height: u32,
    pub rt_format: u32,
    pub num_targets: u32,
    pub dec: Option<Arc<V4l2DecoderHandle>>,
    pub enc: Option<Arc<V4l2EncoderHandle>>,
    pub enc_params: EncSessionParams,
    pub cur_encode_pin: Option<EncodePin>,
    pub pending_coded_bufs: VecDeque<(sys::VABufferID, sys::VASurfaceID, Codec)>,
    pub submit_gen: u32,
    pub cur_target: Option<sys::VASurfaceID>,
    pub pic_bufs: Vec<sys::VABufferID>,
    pub last_vps: Vec<u8>,
    pub last_sps: Vec<u8>,
    pub last_pps: Vec<u8>,
    pub last_pps_id: Option<u32>,
    pub last_def_l0: u8,
    pub last_def_l1: u8,
    pub pps_def_l0_locked: bool,
    pub pps_def_l1_locked: bool,
    pub staging: Vec<u8>,
    pub pinned_captures: HashMap<u32, CapturePin>,
}

pub(crate) struct DriverState {
    pub next_id: u32,
    pub configs: HashMap<sys::VAConfigID, Config>,
    pub surfaces: HashMap<sys::VASurfaceID, Surface>,
    pub contexts: HashMap<sys::VAContextID, Context>,
    pub buffers: HashMap<sys::VABufferID, Buffer>,
    pub images: HashMap<sys::VAImageID, Image>,
}

impl DriverState {
    pub(crate) fn alloc_id(&mut self) -> u32 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    pub(crate) fn release_surface_capture(&mut self, surface_id: sys::VASurfaceID) {
        let Some(s) = self.surfaces.get_mut(&surface_id) else {
            return;
        };
        let SurfState::Ready { owner_ctx, frame } = s.state else {
            return;
        };
        s.state = SurfState::Idle {
            owner_ctx: Some(owner_ctx),
        };
        if let Some(c) = self.contexts.get_mut(&owner_ctx) {
            if let Some(pin) = c.pinned_captures.get_mut(&frame.cap_index) {
                pin.deferred_requeue = true;
            } else if let Some(dec) = c.dec.as_ref() {
                let _ = dec.requeue_capture(frame.cap_index);
            }
        }
    }

    pub(crate) fn pin_capture(&mut self, ctx_id: sys::VAContextID, cap_index: u32) {
        if let Some(c) = self.contexts.get_mut(&ctx_id) {
            c.pinned_captures
                .entry(cap_index)
                .or_insert(CapturePin {
                    count: 0,
                    deferred_requeue: false,
                })
                .count += 1;
        }
    }

    pub(crate) fn unpin_capture(&mut self, ctx_id: sys::VAContextID, cap_index: u32) {
        let Some(c) = self.contexts.get_mut(&ctx_id) else {
            return;
        };
        let should_requeue = match c.pinned_captures.get_mut(&cap_index) {
            Some(pin) if pin.count > 1 => {
                pin.count -= 1;
                false
            }
            Some(_) => c
                .pinned_captures
                .remove(&cap_index)
                .is_some_and(|pin| pin.deferred_requeue),
            None => false,
        };
        if should_requeue && let Some(dec) = c.dec.as_ref() {
            let _ = dec.requeue_capture(cap_index);
        }
    }
}

pub(crate) struct Driver {
    pub caps: DriverCaps,
    state: Mutex<DriverState>,
}

impl Driver {
    pub(crate) fn lock_state(&self) -> MutexGuard<'_, DriverState> {
        self.state.lock_unpoison()
    }
}

pub(crate) struct CapturePinGuard<'a> {
    driver: &'a Driver,
    ctx_id: sys::VAContextID,
    cap_index: u32,
}

impl<'a> CapturePinGuard<'a> {
    pub(crate) fn new(driver: &'a Driver, ctx_id: sys::VAContextID, cap_index: u32) -> Self {
        Self {
            driver,
            ctx_id,
            cap_index,
        }
    }
}

impl Drop for CapturePinGuard<'_> {
    fn drop(&mut self) {
        self.driver
            .lock_state()
            .unpin_capture(self.ctx_id, self.cap_index);
    }
}

/// Returns the driver state attached to an initialized `VADriverContextP`, or `None` if `ctx`
/// is null or has already been torn down by `vaTerminate`.
pub(crate) unsafe fn get_driver<'a>(ctx: sys::VADriverContextP) -> Option<&'a Driver> {
    if ctx.is_null() {
        return None;
    }
    // SAFETY: `ctx` is non-null; `pDriverData` is null before init / after `vaTerminate` or points
    // to the live `Driver` boxed in `va_driver_init`.
    let data = unsafe { (*ctx).pDriverData };
    if data.is_null() {
        return None;
    }
    // SAFETY: `pDriverData` is non-null and stays valid until `vaTerminate`.
    Some(unsafe { &*data.cast::<Driver>() })
}

unsafe extern "C" fn va_terminate(ctx: sys::VADriverContextP) -> sys::VAStatus {
    if ctx.is_null() {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    // SAFETY: `ctx` is non-null; if `pDriverData` is non-null it came from `Box::into_raw`.
    unsafe {
        let data = (*ctx).pDriverData;
        if !data.is_null() {
            drop(Box::from_raw(data.cast::<Driver>()));
            (*ctx).pDriverData = ptr::null_mut();
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

#[allow(
    clippy::too_many_arguments,
    reason = "VA-API `vaCreateContext` C ABI vtable entry requires exact 8-parameter signature"
)]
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
    if context.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    let Some(cfg) = st.configs.get(&config_id) else {
        return sys::VA_STATUS_ERROR_INVALID_CONFIG as sys::VAStatus;
    };
    let (profile, entrypoint, rt_format, rc_mode) =
        (cfg.profile, cfg.entrypoint, cfg.rt_format, cfg.rc_mode);
    let codec = config::va_profile_to_codec_profile(profile)
        .map_or(Codec::H264, crate::caps::CodecProfile::codec);
    let width = w.max(0) as u32;
    let height = h.max(0) as u32;
    let is_cbr = rc_mode == sys::VA_RC_CBR;
    let id = st.alloc_id();
    st.contexts.insert(
        id,
        Context {
            profile,
            entrypoint,
            width,
            height,
            rt_format,
            num_targets: if num_targets > 0 {
                num_targets as u32
            } else {
                28
            },
            dec: None,
            enc: None,
            enc_params: EncSessionParams::for_context(codec, width, height, is_cbr),
            cur_encode_pin: None,
            pending_coded_bufs: VecDeque::new(),
            submit_gen: 0,
            cur_target: None,
            pic_bufs: Vec::new(),
            last_vps: Vec::new(),
            last_sps: Vec::new(),
            last_pps: Vec::new(),
            last_pps_id: None,
            last_def_l0: 0,
            last_def_l1: 0,
            pps_def_l0_locked: false,
            pps_def_l1_locked: false,
            staging: Vec::new(),
            pinned_captures: HashMap::new(),
        },
    );
    // SAFETY: `context` was checked non-null.
    unsafe { *context = id };
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

unsafe extern "C" fn va_destroy_context(
    ctx: sys::VADriverContextP,
    context_id: sys::VAContextID,
) -> sys::VAStatus {
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    let Some(removed) = st.contexts.remove(&context_id) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    if let Some(pin) = removed.cur_encode_pin {
        st.unpin_capture(pin.dec_ctx, pin.frame.cap_index);
    }
    for s in st.surfaces.values_mut() {
        if s.owner_ctx() == Some(context_id) {
            s.state = SurfState::Idle { owner_ctx: None };
        }
    }
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}

fn populate_vtable(v: &mut sys::VADriverVTable) {
    v.vaTerminate = Some(va_terminate);
    v.vaQueryConfigProfiles = Some(config::va_query_config_profiles);
    v.vaQueryConfigEntrypoints = Some(config::va_query_config_entrypoints);
    v.vaGetConfigAttributes = Some(config::va_get_config_attributes);
    v.vaCreateConfig = Some(config::va_create_config);
    v.vaDestroyConfig = Some(config::va_destroy_config);
    v.vaQueryConfigAttributes = Some(config::va_query_config_attributes);
    v.vaCreateSurfaces = Some(surface::va_create_surfaces);
    v.vaCreateSurfaces2 = Some(surface::va_create_surfaces2);
    v.vaDestroySurfaces = Some(surface::va_destroy_surfaces);
    v.vaQuerySurfaceAttributes = Some(config::va_query_surface_attributes);
    v.vaCreateContext = Some(va_create_context);
    v.vaDestroyContext = Some(va_destroy_context);
    v.vaCreateBuffer = Some(buffer::va_create_buffer);
    v.vaBufferSetNumElements = Some(buffer::va_buffer_set_num_elements);
    v.vaMapBuffer = Some(buffer::va_map_buffer);
    v.vaUnmapBuffer = Some(buffer::va_unmap_buffer);
    v.vaDestroyBuffer = Some(buffer::va_destroy_buffer);
    v.vaBufferInfo = Some(buffer::va_buffer_info);
    v.vaSyncBuffer = Some(buffer::va_sync_buffer);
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
    v.vaQuerySubpictureFormats = Some(config::va_query_subpicture_formats);
    v.vaCreateSubpicture = Some(config::va_create_subpicture);
    v.vaDestroySubpicture = Some(config::va_destroy_subpicture);
    v.vaSetSubpictureImage = Some(config::va_set_subpicture_image);
    v.vaSetSubpictureChromakey = Some(config::va_set_subpicture_chromakey);
    v.vaSetSubpictureGlobalAlpha = Some(config::va_set_subpicture_global_alpha);
    v.vaAssociateSubpicture = Some(config::va_associate_subpicture);
    v.vaDeassociateSubpicture = Some(config::va_deassociate_subpicture);
    v.vaQueryDisplayAttributes = Some(config::va_query_display_attributes);
    v.vaGetDisplayAttributes = Some(config::va_get_display_attributes);
    v.vaSetDisplayAttributes = Some(config::va_set_display_attributes);
}

pub(crate) unsafe fn va_driver_init(ctx: sys::VADriverContextP) -> sys::VAStatus {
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
    ctx_ref.max_entrypoints = 4;
    ctx_ref.max_attributes = 16;
    ctx_ref.max_image_formats = 8;
    ctx_ref.max_subpic_formats = 1;
    ctx_ref.max_display_attributes = 1;
    ctx_ref.str_vendor = c"ASL Hardware Video Codec (V4L2 M2M)".as_ptr();
    ctx_ref.pDriverData = Box::into_raw(drv).cast::<c_void>();

    // SAFETY: `ctx_ref.vtable` was verified non-null above.
    populate_vtable(unsafe { &mut *ctx_ref.vtable });
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
