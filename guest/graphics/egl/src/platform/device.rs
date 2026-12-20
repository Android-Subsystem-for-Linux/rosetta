use super::*;
use std::{
    collections::HashMap,
    ffi::CString,
    sync::{LazyLock, Mutex},
};

const EGL_DRM_RENDER_NODE_FILE_EXT: u32 = 0x3377;
const PRIMARY_NODE_PATH: &CStr = c"/dev/dri/card0";
const RENDER_NODE_PATH: &CStr = c"/dev/dri/renderD128";
const DEVICE_EXTENSIONS: &CStr = c"EGL_EXT_device_drm EGL_EXT_device_drm_render_node";
const EXTRA_DISPLAY_EXTENSIONS: &[&str] = &[
    "EGL_KHR_image",
    "EGL_KHR_surfaceless_context",
    "EGL_KHR_no_config_context",
    "EGL_EXT_image_dma_buf_import",
    "EGL_EXT_image_dma_buf_import_modifiers",
    "EGL_EXT_device_query",
    "EGL_KHR_swap_buffers_with_damage",
    "EGL_EXT_swap_buffers_with_damage",
    "EGL_EXT_buffer_age",
    "EGL_KHR_get_all_proc_addresses",
];

static DRM_DEVICE: u8 = 0;

pub(crate) fn egl_device() -> EGLDeviceEXT {
    (&raw const DRM_DEVICE).cast_mut().cast()
}

pub(crate) fn is_valid_device(device: EGLDeviceEXT) -> bool {
    device == egl_device()
}

static DISPLAY_EXT_CACHE: LazyLock<Mutex<HashMap<usize, Box<CStr>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn has_ext(exts: &str, name: &str) -> bool {
    exts.split_ascii_whitespace().any(|tok| tok == name)
}

pub(crate) fn augmented_display_extensions(dpy: EGLDisplay, raw: *const c_char) -> *const c_char {
    if raw.is_null() {
        return ptr::null();
    }
    // SAFETY: `raw` is a NUL-terminated EGL extension string from the native backend.
    let base = unsafe { CStr::from_ptr(raw) }.to_string_lossy();
    let mut cache = asl_foundation::sync::lock_unpoison(&DISPLAY_EXT_CACHE);
    if let Some(entry) = cache.get(&(dpy as usize)) {
        return entry.as_ptr();
    }
    let mut merged = base.into_owned();
    for &ext in EXTRA_DISPLAY_EXTENSIONS {
        if !has_ext(&merged, ext) {
            if !merged.is_empty() && !merged.ends_with(' ') {
                merged.push(' ');
            }
            merged.push_str(ext);
        }
    }
    let Ok(cs) = CString::new(merged) else {
        return raw;
    };
    cache
        .entry(dpy as usize)
        .or_insert_with(|| cs.into_boxed_c_str())
        .as_ptr()
}

pub unsafe fn QueryDevicesEXT(
    max_devices: EGLint,
    devices: *mut EGLDeviceEXT,
    num_devices: *mut EGLint,
) -> EGLBoolean {
    if num_devices.is_null() || (!devices.is_null() && max_devices < 1) {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    if devices.is_null() {
        // SAFETY: `num_devices` is verified non-null above.
        unsafe { *num_devices = 1 };
        backend::success();
        return e::TRUE;
    }
    // SAFETY: caller provides room for at least `max_devices >= 1` handles and a valid count out-ptr.
    unsafe {
        *devices = egl_device();
        *num_devices = 1;
    }
    backend::success();
    e::TRUE
}

pub unsafe fn QueryDeviceStringEXT(device: EGLDeviceEXT, name: EGLint) -> *const c_char {
    if !is_valid_device(device) {
        backend::error(e::BAD_DEVICE_EXT);
        return ptr::null();
    }
    match name as u32 {
        e::EXTENSIONS => {
            backend::success();
            DEVICE_EXTENSIONS.as_ptr()
        }
        e::DRM_DEVICE_FILE_EXT => {
            backend::success();
            PRIMARY_NODE_PATH.as_ptr()
        }
        EGL_DRM_RENDER_NODE_FILE_EXT => {
            backend::success();
            RENDER_NODE_PATH.as_ptr()
        }
        _ => {
            backend::error(e::BAD_PARAMETER);
            ptr::null()
        }
    }
}

pub unsafe fn QueryDeviceAttribEXT(
    device: EGLDeviceEXT,
    _attribute: EGLint,
    value: *mut EGLAttrib,
) -> EGLBoolean {
    if !is_valid_device(device) {
        backend::error(e::BAD_DEVICE_EXT);
        return e::FALSE;
    }
    if value.is_null() {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    backend::error(e::BAD_ATTRIBUTE);
    e::FALSE
}

pub unsafe fn QueryDisplayAttribEXT(
    d: EGLDisplay,
    attribute: EGLint,
    value: *mut EGLAttrib,
) -> EGLBoolean {
    if display::require_initialized(d).is_none() {
        return e::FALSE;
    }
    if value.is_null() {
        backend::error(e::BAD_PARAMETER);
        return e::FALSE;
    }
    if attribute as u32 == e::DEVICE_EXT {
        // SAFETY: `value` is verified non-null above.
        unsafe { *value = egl_device() as EGLAttrib };
        backend::success();
        return e::TRUE;
    }
    backend::error(e::BAD_ATTRIBUTE);
    e::FALSE
}
