//! `EGL_PLATFORM_GBM_KHR` window surface backed by `libasl.graphics.gbm.so` `gbm_surface` ring slots.

use crate::{bridge::sys, native};
use libloading::{Library, os::unix::Library as UnixLibrary};
use std::{
    collections::HashMap,
    error::Error,
    ffi::{c_int, c_void},
    os::fd::{AsFd, FromRawFd, OwnedFd},
    sync::OnceLock,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

type GetInfoFn = unsafe extern "C" fn(*mut c_void, *mut u32, *mut u32, *mut u32, *mut u32) -> c_int;
type AcquireBackFn = unsafe extern "C" fn(*mut c_void, u32, *mut u32, *mut c_int) -> c_int;
type PresentSlotFn = unsafe extern "C" fn(*mut c_void, u32) -> c_int;
type CancelSlotFn = unsafe extern "C" fn(*mut c_void, u32) -> c_int;

struct GbmBridge {
    _lib: Option<Library>,
    get_info: GetInfoFn,
    acquire_back: AcquireBackFn,
    present_slot: PresentSlotFn,
    cancel_slot: CancelSlotFn,
}

// SAFETY: Resolved function pointers live for the process lifetime via retained DSO handle.
unsafe impl Send for GbmBridge {}
// SAFETY: Function pointers are immutable after OnceLock initialization.
unsafe impl Sync for GbmBridge {}

impl GbmBridge {
    fn get() -> Result<&'static Self> {
        static BRIDGE: OnceLock<std::result::Result<GbmBridge, String>> = OnceLock::new();
        BRIDGE
            .get_or_init(Self::load)
            .as_ref()
            .map_err(|e| e.clone().into())
    }

    fn load() -> std::result::Result<Self, String> {
        // Prefer the already-loaded `libgbm.so.1` / `libasl.graphics.gbm.so` in the caller's process
        // so `gbm_surface*` pointers share the exact same allocator and mutex state.
        let this = UnixLibrary::this();
        // SAFETY: Symbol signatures match `guest/graphics/gbm/src/surface.rs` exports.
        let loaded_in_process = unsafe {
            let get_info = this.get::<GetInfoFn>(b"asl_gbm_surface_get_info\0").ok();
            let acquire = this
                .get::<AcquireBackFn>(b"asl_gbm_surface_acquire_back\0")
                .ok();
            let present = this
                .get::<PresentSlotFn>(b"asl_gbm_surface_present_slot\0")
                .ok();
            let cancel = this
                .get::<CancelSlotFn>(b"asl_gbm_surface_cancel_slot\0")
                .ok();
            match (get_info, acquire, present, cancel) {
                (Some(g), Some(a), Some(p), Some(c)) => Some(Self {
                    _lib: None,
                    get_info: *g,
                    acquire_back: *a,
                    present_slot: *p,
                    cancel_slot: *c,
                }),
                _ => None,
            }
        };
        if let Some(bridge) = loaded_in_process {
            return Ok(bridge);
        }
        // SAFETY: `libasl.graphics.egl.so` RPATH includes `$ORIGIN` where `libasl.graphics.gbm.so` resides.
        let lib = unsafe { Library::new("libasl.graphics.gbm.so") }
            .or_else(|_| unsafe { Library::new("libgbm.so.1") })
            .map_err(|e| format!("failed to load libasl.graphics.gbm.so: {e}"))?;
        // SAFETY: Symbol signatures match `guest/graphics/gbm/src/surface.rs` exports.
        let (get_info, acquire_back, present_slot, cancel_slot) = unsafe {
            (
                *lib.get::<GetInfoFn>(b"asl_gbm_surface_get_info\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<AcquireBackFn>(b"asl_gbm_surface_acquire_back\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<PresentSlotFn>(b"asl_gbm_surface_present_slot\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<CancelSlotFn>(b"asl_gbm_surface_cancel_slot\0")
                    .map_err(|e| e.to_string())?,
            )
        };
        Ok(Self {
            _lib: Some(lib),
            get_info,
            acquire_back,
            present_slot,
            cancel_slot,
        })
    }
}

fn ahb_format_for_drm(fourcc: u32) -> u32 {
    match fourcc {
        sys::ASL_DRM_BGRA | sys::ASL_DRM_XRGB => sys::ASL_AHB_BGRA,
        sys::ASL_DRM_ABGR2101010 | sys::ASL_DRM_XBGR2101010 => sys::ASL_AHB_RGBA1010102,
        sys::ASL_DRM_ABGR16161616F => sys::ASL_AHB_RGBA16F,
        _ => sys::ASL_AHB_RGBA,
    }
}

pub(crate) struct GbmWindow {
    bridge: &'static GbmBridge,
    surface: *mut c_void,
    width: u32,
    height: u32,
    format: u32,
    native: native::Window,
    slots: HashMap<u32, native::Buffer>,
    slot_submitted: HashMap<u32, u64>,
    current: u32,
    frame_seq: u64,
    failed: bool,
}

// SAFETY: All operations on `GbmWindow` are serialized by the owning EGL surface mutex.
unsafe impl Send for GbmWindow {}

impl GbmWindow {
    pub fn new(gbm_surface: *mut c_void) -> Result<Self> {
        if gbm_surface.is_null() {
            return Err("gbm_surface is null".into());
        }
        let bridge = GbmBridge::get()?;
        let (mut w, mut h, mut format, mut flags) = (0, 0, 0, 0);
        // SAFETY: `gbm_surface` is a caller-provided live `gbm_surface*`.
        let rc = unsafe { (bridge.get_info)(gbm_surface, &mut w, &mut h, &mut format, &mut flags) };
        if rc != 0 || w == 0 || h == 0 {
            return Err(format!("invalid gbm_surface {gbm_surface:p}").into());
        }
        let w16 = u16::try_from(w).unwrap_or(u16::MAX);
        let h16 = u16::try_from(h).unwrap_or(u16::MAX);
        let mut native = native::Window::new_with_format(w16, h16, ahb_format_for_drm(format))?;
        let mut slots = HashMap::new();
        let current =
            Self::acquire_slot(bridge, gbm_surface, w, h, format, &mut native, &mut slots)?;
        let first = slots.get_mut(&current).ok_or("acquired GBM slot missing")?;
        native.queue(first);
        Ok(Self {
            bridge,
            surface: gbm_surface,
            width: w,
            height: h,
            format,
            native,
            slots,
            slot_submitted: HashMap::new(),
            current,
            frame_seq: 0,
            failed: false,
        })
    }

    fn acquire_slot(
        bridge: &'static GbmBridge,
        surface: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
        native: &mut native::Window,
        slots: &mut HashMap<u32, native::Buffer>,
    ) -> Result<u32> {
        let imported_mask = slots
            .keys()
            .filter(|&&idx| idx < u32::BITS)
            .fold(0u32, |mask, &idx| mask | (1u32 << idx));
        let mut slot_idx = 0u32;
        let mut raw_fd = -1;
        // SAFETY: `surface` is live; returns 0 on success with `raw_fd == -1` when `slot_idx` was
        // already set in `imported_mask`, or a fresh caller-owned PRIME dma-buf FD otherwise.
        let rc =
            unsafe { (bridge.acquire_back)(surface, imported_mask, &mut slot_idx, &mut raw_fd) };
        if rc != 0 {
            return Err("gbm_surface has no free back buffers".into());
        }
        match slots.entry(slot_idx) {
            std::collections::hash_map::Entry::Occupied(_) => {
                if raw_fd >= 0 {
                    // SAFETY: closes unexpected fresh FD if `slot_idx >= 32` exceeded `imported_mask`.
                    let _ = unsafe { OwnedFd::from_raw_fd(raw_fd) };
                }
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                if raw_fd < 0 {
                    // SAFETY: `slot_idx` was just acquired as `Back` on live `surface`.
                    unsafe { (bridge.cancel_slot)(surface, slot_idx) };
                    return Err(
                        format!("gbm_surface slot {slot_idx} acquired without PRIME fd").into(),
                    );
                }
                // SAFETY: `asl_gbm_surface_acquire_back` transfers ownership of `raw_fd`.
                let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
                let buf = match native.import_fd(width, height, format, fd) {
                    Ok(buf) => buf,
                    Err(err) => {
                        // SAFETY: `slot_idx` was just acquired as `Back` on live `surface`.
                        unsafe { (bridge.cancel_slot)(surface, slot_idx) };
                        return Err(err.into());
                    }
                };
                e.insert(buf);
            }
        }
        Ok(slot_idx)
    }

    pub fn handle(&mut self) -> usize {
        self.native.handle()
    }

    pub fn buffer_age(&self) -> i32 {
        crate::logic::compute_buffer_age(
            self.frame_seq,
            self.slot_submitted.get(&self.current).copied(),
            true,
        )
    }

    pub fn swap(&mut self, backend_swap: impl FnOnce() -> bool) -> Result<()> {
        if self.failed {
            return Err("the GBM presentation surface was lost".into());
        }
        let result = self.next_frame(backend_swap);
        self.failed = result.is_err();
        result
    }

    fn next_frame(&mut self, backend_swap: impl FnOnce() -> bool) -> Result<()> {
        let next = Self::acquire_slot(
            self.bridge,
            self.surface,
            self.width,
            self.height,
            self.format,
            &mut self.native,
            &mut self.slots,
        )?;
        let next_buf = self
            .slots
            .get_mut(&next)
            .ok_or("acquired GBM slot missing")?;
        self.native.queue(next_buf);
        if !backend_swap() {
            // SAFETY: `next` was acquired as `Back` above and was not presented.
            unsafe { (self.bridge.cancel_slot)(self.surface, next) };
            return Err("gfxstream eglSwapBuffers failed on GBM surface".into());
        }
        self.frame_seq = self.frame_seq.saturating_add(1);
        let submitted_idx = self.current;
        self.slot_submitted.insert(submitted_idx, self.frame_seq);
        let submitted = self
            .slots
            .get_mut(&submitted_idx)
            .ok_or("current GBM slot missing")?;
        if let Some(fence) = self.native.take(submitted)? {
            submitted.import_write_sync_file(fence.as_fd())?;
        }
        self.current = next;
        // SAFETY: marks `submitted_idx` ready for `gbm_surface_lock_front_buffer`.
        let rc = unsafe { (self.bridge.present_slot)(self.surface, submitted_idx) };
        if rc != 0 {
            return Err("asl_gbm_surface_present_slot failed".into());
        }
        Ok(())
    }
}

impl Drop for GbmWindow {
    fn drop(&mut self) {
        // SAFETY: per EGL/GBM contract, `gbm_surface` outlives its `EGLSurface`;
        // cancelling the unpresented back slot returns it to `Free` for future surfaces.
        unsafe { (self.bridge.cancel_slot)(self.surface, self.current) };
    }
}
