//! Top-level `wlr_backend` lifecycle coordinating control socket, virtual output, input devices,
//! and seat bridge.

use crate::{
    control::{AslControl, ControlCallbacks},
    input::{AslInput, create_input, destroy_input, emit_input_devices},
    output::{
        AslOutput, create_output, destroy_output, on_configure, on_frame_done, on_visibility,
        output_wlr,
    },
    seat_bridge,
    sys::{
        WLR_BUFFER_CAP_DATA_PTR, container_of, wl_display, wl_display_add_destroy_listener,
        wl_display_get_event_loop, wl_list_remove, wl_listener, wl_signal_emit_mutable,
        wlr_backend, wlr_backend_destroy, wlr_backend_finish, wlr_backend_impl, wlr_backend_init,
        wlr_output_schedule_frame,
    },
};
use std::{ffi::c_void, mem, ptr};

#[repr(C)]
pub(crate) struct AslBackend {
    base: wlr_backend,
    display: *mut wl_display,
    display_destroy: wl_listener,
    ctrl: *mut AslControl,
    output: *mut AslOutput,
    input: *mut AslInput,
    bgra_supported: bool,
    started: bool,
}

static ASL_BACKEND_IMPL: wlr_backend_impl = wlr_backend_impl {
    start: Some(asl_backend_start),
    destroy: Some(asl_backend_destroy),
    get_drm_fd: None,
    get_buffer_caps: Some(asl_backend_get_buffer_caps),
};

/// Creates the `AslBackend` and connects it to the host display server.
///
/// # Safety
/// `display` must be a valid `wl_display` on the compositor's main thread.
pub(crate) unsafe fn create_backend(display: *mut wl_display) -> *mut wlr_backend {
    // SAFETY: `display` is valid; all sub-objects remain pinned until `asl_backend_destroy`.
    unsafe {
        let event_loop = wl_display_get_event_loop(display);
        let Some((ctrl, info)) = AslControl::connect(event_loop) else {
            return ptr::null_mut();
        };

        let backend = Box::new(AslBackend {
            base: mem::zeroed(),
            display,
            display_destroy: mem::zeroed(),
            ctrl,
            output: ptr::null_mut(),
            input: ptr::null_mut(),
            bgra_supported: info.bgra_supported,
            started: false,
        });
        let raw = Box::into_raw(backend);
        wlr_backend_init(&raw mut (*raw).base, &raw const ASL_BACKEND_IMPL);

        let output = create_output(&raw mut (*raw).base, display, ctrl, &info);
        if output.is_null() {
            AslControl::destroy(ctrl);
            drop(Box::from_raw(raw));
            return ptr::null_mut();
        }
        (*raw).output = output;

        seat_bridge::set_control(ctrl);
        (*ctrl).set_callbacks(
            ControlCallbacks {
                on_frame_done: Some(on_frame_done),
                on_configure: Some(on_configure),
                on_visibility: Some(on_visibility),
                on_clipboard: Some(seat_bridge::on_clipboard),
                on_ime_commit: Some(seat_bridge::on_ime_commit),
            },
            output.cast(),
        );

        (*raw).input = create_input(event_loop, &raw mut (*raw).base);
        (*raw).display_destroy.notify = Some(handle_display_destroy);
        wl_display_add_destroy_listener(display, &raw mut (*raw).display_destroy);
        &raw mut (*raw).base
    }
}

/// Checks whether `backend` is an `AslBackend`.
///
/// # Safety
/// `backend` must be null or a valid `wlr_backend`.
pub(crate) unsafe fn is_asl_backend(backend: *mut wlr_backend) -> bool {
    // SAFETY: caller guarantees `backend` is null or valid.
    !backend.is_null() && unsafe { (*backend).impl_ == &raw const ASL_BACKEND_IMPL }
}

/// Returns the `AslControl` owned by `backend`.
///
/// # Safety
/// `backend` must be a valid `AslBackend` (`is_asl_backend(backend)` is true).
pub(crate) unsafe fn backend_control(backend: *mut wlr_backend) -> *mut AslControl {
    // SAFETY: caller verified `backend` is an `AslBackend`.
    unsafe { (*container_of!(backend, AslBackend, base)).ctrl }
}

/// Returns whether the host reported BGRA upload support.
///
/// # Safety
/// `backend` must be a valid `AslBackend`.
pub(crate) unsafe fn backend_bgra_supported(backend: *mut wlr_backend) -> bool {
    // SAFETY: caller verified `backend` is an `AslBackend`.
    unsafe { (*container_of!(backend, AslBackend, base)).bgra_supported }
}

unsafe extern "C" fn asl_backend_start(wlr_backend: *mut wlr_backend) -> bool {
    // SAFETY: `wlr_backend` is embedded inside a live `AslBackend`.
    unsafe {
        let b = &mut *container_of!(wlr_backend, AslBackend, base);
        if b.started {
            return true;
        }
        b.started = true;
        let out = output_wlr(b.output);
        wl_signal_emit_mutable(&raw mut b.base.events.new_output, out.cast());
        emit_input_devices(b.input);
        wlr_output_schedule_frame(out);
        true
    }
}

unsafe extern "C" fn asl_backend_destroy(wlr_backend: *mut wlr_backend) {
    // SAFETY: `wlr_backend` is embedded inside a `Box<AslBackend>`.
    unsafe {
        let raw = container_of!(wlr_backend, AslBackend, base);
        let mut b = Box::from_raw(raw);
        wl_list_remove(&raw mut b.display_destroy.link);
        wlr_backend_finish(&raw mut b.base);
        seat_bridge::set_control(ptr::null_mut());
        destroy_input(b.input);
        destroy_output(b.output);
        AslControl::destroy(b.ctrl);
    }
}

unsafe extern "C" fn asl_backend_get_buffer_caps(_wlr_backend: *mut wlr_backend) -> u32 {
    WLR_BUFFER_CAP_DATA_PTR
}

unsafe extern "C" fn handle_display_destroy(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `display_destroy` inside a live `AslBackend`.
    unsafe {
        let b = container_of!(listener, AslBackend, display_destroy);
        wlr_backend_destroy(&raw mut (*b).base);
    }
}
