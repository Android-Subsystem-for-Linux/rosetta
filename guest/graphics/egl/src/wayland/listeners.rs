//! Wayland C listener tables and callbacks for `zwp_linux_dmabuf_v1`, `wl_registry`,
//! `wl_buffer`, and frame `wl_callback`.

use crate::{
    bridge::sys,
    wayland_client::{Listener, WaylandClient, WlArgument},
};
use std::{
    ffi::{CStr, c_char, c_void},
    ptr,
    sync::atomic::{AtomicBool, AtomicPtr, Ordering},
};

pub(super) const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub(super) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

pub(super) struct DmabufCaps {
    pub supports_invalid_rgba: AtomicBool,
    pub supports_linear_rgba: AtomicBool,
}

unsafe extern "C" fn dmabuf_format(_data: *mut c_void, _dmabuf: *mut c_void, _format: u32) {}

unsafe extern "C" fn dmabuf_modifier(
    data: *mut c_void,
    _dmabuf: *mut c_void,
    format: u32,
    modifier_hi: u32,
    modifier_lo: u32,
) {
    if data.is_null() || format != sys::ASL_DRM_RGBA {
        return;
    }
    // SAFETY: `data` points to `Display`'s `Arc<DmabufCaps>` alive until `dmabuf` is destroyed.
    let caps = unsafe { &*data.cast::<DmabufCaps>() };
    let modifier = (u64::from(modifier_hi) << 32) | u64::from(modifier_lo);
    if modifier == DRM_FORMAT_MOD_INVALID {
        caps.supports_invalid_rgba.store(true, Ordering::Release);
    } else if modifier == DRM_FORMAT_MOD_LINEAR {
        caps.supports_linear_rgba.store(true, Ordering::Release);
    }
}

pub(super) static DMABUF_LISTENER: Listener<2> = Listener([
    dmabuf_format as *const c_void,
    dmabuf_modifier as *const c_void,
]);

pub(super) struct RegistryBind {
    pub client: &'static WaylandClient,
    pub dmabuf: *mut c_void,
    pub dmabuf_version: u32,
    pub syncobj_manager: *mut c_void,
}

unsafe extern "C" fn registry_global(
    data: *mut c_void,
    registry: *mut c_void,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    if data.is_null() || interface.is_null() {
        return;
    }
    // SAFETY: Wayland passes a valid NUL-terminated global interface name and our RegistryBind.
    let iface = unsafe { CStr::from_ptr(interface) };
    // SAFETY: data points to RegistryBind live on the stack for the duration of roundtrip_queue.
    let state = unsafe { &mut *data.cast::<RegistryBind>() };
    if iface == c"zwp_linux_dmabuf_v1" && version >= 2 && state.dmabuf.is_null() {
        let bind_version = version.min(3);
        let mut args = [
            WlArgument { u: name },
            WlArgument { s: interface },
            WlArgument { u: bind_version },
            WlArgument { o: ptr::null_mut() },
        ];
        // SAFETY: wl_registry::bind is opcode 0 with signature "usun".
        state.dmabuf = unsafe {
            (state.client.proxy_marshal_array_constructor_versioned)(
                registry,
                0,
                args.as_mut_ptr(),
                &*state.client.dmabuf_interface,
                bind_version,
            )
        };
        state.dmabuf_version = bind_version;
    } else if iface == c"wp_linux_drm_syncobj_manager_v1"
        && version >= 1
        && state.syncobj_manager.is_null()
    {
        let mut args = [
            WlArgument { u: name },
            WlArgument { s: interface },
            WlArgument { u: 1 },
            WlArgument { o: ptr::null_mut() },
        ];
        // SAFETY: wl_registry::bind is opcode 0 with signature "usun".
        state.syncobj_manager = unsafe {
            (state.client.proxy_marshal_array_constructor_versioned)(
                registry,
                0,
                args.as_mut_ptr(),
                &*state.client.syncobj_manager_interface,
                1,
            )
        };
    }
}

unsafe extern "C" fn registry_global_remove(
    _data: *mut c_void,
    _registry: *mut c_void,
    _name: u32,
) {
}

pub(super) static REGISTRY_LISTENER: Listener<2> = Listener([
    registry_global as *const c_void,
    registry_global_remove as *const c_void,
]);

unsafe extern "C" fn buffer_release(data: *mut c_void, _buffer: *mut c_void) {
    if !data.is_null() {
        // SAFETY: data points to the slot's boxed AtomicBool retained until buffer destruction.
        let busy = unsafe { &*data.cast::<AtomicBool>() };
        busy.store(false, Ordering::Release);
    }
}

pub(super) static BUFFER_LISTENER: Listener<1> = Listener([buffer_release as *const c_void]);

unsafe extern "C" fn frame_done(data: *mut c_void, callback: *mut c_void, _time: u32) {
    if !data.is_null() {
        // SAFETY: data points to WaylandDisplay's Arc<AtomicPtr<c_void>> alive until drop.
        let slot = unsafe { &*data.cast::<AtomicPtr<c_void>>() };
        let _ = slot.compare_exchange(
            callback,
            ptr::null_mut(),
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
    if let Ok(client) = WaylandClient::get()
        && !callback.is_null()
    {
        // SAFETY: wl_callback is destroyed on its done event per Wayland protocol.
        unsafe { (client.proxy_destroy)(callback) };
    }
}

pub(super) static CALLBACK_LISTENER: Listener<1> = Listener([frame_done as *const c_void]);
