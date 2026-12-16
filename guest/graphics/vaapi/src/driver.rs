//! Core VA-API driver state, surface/context lifecycle, and vtable initialization.

use crate::{
    config, image, picture, sys,
    v4l2::{self, V4l2Caps, V4l2Decoder, V4l2Frame},
};
use std::{
    collections::HashMap,
    ffi::{c_int, c_uint, c_void},
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Clone, Copy)]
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
}

pub(crate) struct Config {
    pub profile: sys::VAProfile,
    pub entrypoint: sys::VAEntrypoint,
    pub rt_format: u32,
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
        }
    }
}

pub(crate) struct CapturePin {
    pub count: u32,
    pub deferred_requeue: bool,
}

pub(crate) struct Buffer {
    pub buf_type: sys::VABufferType,
    pub elem_size: u32,
    pub num_elements: u32,
    pub data: Box<[u8]>,
}

pub(crate) struct Image {
    pub buf_id: sys::VABufferID,
    pub format: sys::VAImageFormat,
    pub width: u32,
    pub height: u32,
}

pub(crate) struct Context {
    pub profile: sys::VAProfile,
    pub width: u32,
    pub height: u32,
    pub rt_format: u32,
    pub num_targets: u32,
    pub dec: Option<Arc<Mutex<V4l2Decoder>>>,
    pub submit_gen: u32,
    pub cur_target: Option<sys::VASurfaceID>,
    pub pic_bufs: Vec<sys::VABufferID>,
    pub last_vps: Vec<u8>,
    pub last_sps: Vec<u8>,
    pub last_pps: Vec<u8>,
    pub last_def_l0: u8,
    pub last_def_l1: u8,
    pub staging: Vec<u8>,
    pub pinned_captures: HashMap<u32, CapturePin>,
}

pub(crate) fn lock_decoder(dec: &Mutex<V4l2Decoder>) -> MutexGuard<'_, V4l2Decoder> {
    dec.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
                let _ = lock_decoder(dec).requeue_capture(frame.cap_index);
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
            let _ = lock_decoder(dec).requeue_capture(cap_index);
        }
    }
}

pub(crate) struct Driver {
    pub caps: V4l2Caps,
    state: Mutex<DriverState>,
}

impl Driver {
    pub(crate) fn lock_state(&self) -> MutexGuard<'_, DriverState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
    if num_surfaces == 0 {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    if surfaces.is_null() {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    // SAFETY: `surfaces` is non-null and points to `num_surfaces` writable `VASurfaceID` slots.
    let out = unsafe { std::slice::from_raw_parts_mut(surfaces, num_surfaces as usize) };
    for slot in out {
        let id = st.alloc_id();
        st.surfaces.insert(
            id,
            Surface {
                width,
                height,
                rt_format: format,
                state: SurfState::Idle { owner_ctx: None },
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
    if w <= 0 || h <= 0 || num_surfaces < 0 {
        return sys::VA_STATUS_ERROR_INVALID_PARAMETER as sys::VAStatus;
    }
    // SAFETY: Forwarding validated parameters to `va_create_surfaces2`.
    unsafe {
        va_create_surfaces2(
            ctx,
            format as c_uint,
            w as c_uint,
            h as c_uint,
            surfaces,
            num_surfaces as c_uint,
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
    if list.is_null() || num <= 0 {
        return sys::VA_STATUS_SUCCESS as sys::VAStatus;
    }
    // SAFETY: Caller passes `ctx` from libva; `get_driver` guards null/post-terminate contexts.
    let Some(d) = (unsafe { get_driver(ctx) }) else {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
    };
    let mut st = d.lock_state();
    // SAFETY: `list` is non-null and points to `num` surface IDs.
    let ids = unsafe { std::slice::from_raw_parts(list, num as usize) };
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
    if st.contexts.remove(&context_id).is_none() {
        return sys::VA_STATUS_ERROR_INVALID_CONTEXT as sys::VAStatus;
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
    v.vaCreateSurfaces = Some(va_create_surfaces);
    v.vaCreateSurfaces2 = Some(va_create_surfaces2);
    v.vaDestroySurfaces = Some(va_destroy_surfaces);
    v.vaQuerySurfaceAttributes = Some(config::va_query_surface_attributes);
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
    ctx_ref.max_entrypoints = 2;
    ctx_ref.max_attributes = 8;
    ctx_ref.max_image_formats = 4;
    ctx_ref.max_subpic_formats = 1;
    ctx_ref.max_display_attributes = 1;
    ctx_ref.str_vendor = c"ASL Hardware Video Decoder (V4L2 M2M)".as_ptr();
    ctx_ref.pDriverData = Box::into_raw(drv).cast::<c_void>();

    // SAFETY: `ctx_ref.vtable` was verified non-null above.
    populate_vtable(unsafe { &mut *ctx_ref.vtable });
    sys::VA_STATUS_SUCCESS as sys::VAStatus
}
