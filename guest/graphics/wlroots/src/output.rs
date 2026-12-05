//! `wlr_output` presenting recorded scene layers or direct-scanout 3D buffers to Android
//! `DisplayRole` and driving VSYNC / headless frame pacing.

use crate::{
    allocator::swapchain_buffer_from_wlr,
    control::{AslControl, HostInfo, blend_mode, close_if_valid, compose_mode},
    drm_import::{import_dmabuf_cb_handle, open_render_node, wait_dmabuf_fence},
    proto::{BlendMode, ComposeLayer, ComposeMode},
    sys::{
        ASL_TRANSFORM_NONE, DRM_MOD_INVALID, DRM_MOD_LINEAR, WLR_OUTPUT_PRESENT_HW_CLOCK,
        WLR_OUTPUT_PRESENT_HW_COMPLETION, WLR_OUTPUT_PRESENT_VSYNC, WLR_OUTPUT_PRESENT_ZERO_COPY,
        WLR_OUTPUT_STATE_ADAPTIVE_SYNC_ENABLED, WLR_OUTPUT_STATE_BUFFER,
        WLR_OUTPUT_STATE_GAMMA_LUT, container_of, wl_display, wl_display_get_event_loop,
        wl_event_loop, wl_event_loop_add_timer, wl_event_source, wl_event_source_remove,
        wl_event_source_timer_update, wl_list_insert, wl_list_remove, wl_listener, wl_signal_add,
        wlr_backend, wlr_buffer, wlr_buffer_get_dmabuf, wlr_buffer_lock, wlr_buffer_unlock,
        wlr_dmabuf_attributes, wlr_output, wlr_output_destroy, wlr_output_event_present,
        wlr_output_impl, wlr_output_init, wlr_output_mode, wlr_output_send_frame,
        wlr_output_send_present, wlr_output_send_request_state, wlr_output_set_description,
        wlr_output_set_name, wlr_output_state, wlr_output_state_finish, wlr_output_state_init,
        wlr_output_state_set_custom_mode, wlr_output_state_set_enabled, wlr_output_state_set_scale,
        wlr_output_update_needs_frame, wlr_swapchain_destroy,
    },
};
use std::{
    ffi::{c_int, c_uint, c_void},
    mem,
    os::fd::RawFd,
    ptr,
};

const ASL_HEADLESS_FRAME_MS: c_int = 250;

#[repr(C)]
pub(crate) struct AslOutput {
    wlr_output: wlr_output,
    ctrl: *mut AslControl,
    drm_fd: RawFd,
    event_loop: *mut wl_event_loop,
    headless_timer: *mut wl_event_source,
    commit_listener: wl_listener,
    initial_mode: wlr_output_mode,
    visible: bool,
    in_flight: bool,
    next_frame_seq: u64,
    inflight_seq: u64,
    inflight_commit_seq: u32,
    inflight_bufs: Vec<*mut wlr_buffer>,
    displayed_bufs: Vec<*mut wlr_buffer>,
}

static ASL_OUTPUT_IMPL: wlr_output_impl = wlr_output_impl {
    set_cursor: None,
    move_cursor: None,
    destroy: Some(asl_output_impl_destroy),
    test: Some(asl_output_test),
    commit: Some(asl_output_commit),
    get_gamma_size: None,
    get_cursor_formats: None,
    get_cursor_sizes: None,
    get_primary_formats: None,
};

/// Creates the `ASL-1` virtual output initialized from `HostHello`.
///
/// # Safety
/// `backend`, `display`, and `ctrl` must remain valid for the lifetime of the output.
pub(crate) unsafe fn create_output(
    backend: *mut wlr_backend,
    display: *mut wl_display,
    ctrl: *mut AslControl,
    info: &HostInfo,
) -> *mut AslOutput {
    // SAFETY: wlroots structs are initialized immediately via `wlr_output_init`.
    let out = Box::new(AslOutput {
        wlr_output: unsafe { mem::zeroed() },
        ctrl,
        drm_fd: open_render_node(),
        event_loop: unsafe { wl_display_get_event_loop(display) },
        headless_timer: ptr::null_mut(),
        commit_listener: unsafe { mem::zeroed() },
        initial_mode: unsafe { mem::zeroed() },
        visible: false,
        in_flight: false,
        next_frame_seq: 0,
        inflight_seq: 0,
        inflight_commit_seq: 0,
        inflight_bufs: Vec::new(),
        displayed_bufs: Vec::new(),
    });
    let raw = Box::into_raw(out);

    // SAFETY: `raw` is heap-pinned and owned by wlroots (`asl_output_impl_destroy` frees it).
    unsafe {
        let mut state: wlr_output_state = mem::zeroed();
        wlr_output_state_init(&raw mut state);
        wlr_output_state_set_enabled(&raw mut state, true);
        wlr_output_state_set_custom_mode(
            &raw mut state,
            info.width as i32,
            info.height as i32,
            info.refresh_mhz as i32,
        );
        wlr_output_state_set_scale(
            &raw mut state,
            if info.scale > 0.0 { info.scale } else { 1.0 },
        );
        wlr_output_init(
            &raw mut (*raw).wlr_output,
            backend,
            &raw const ASL_OUTPUT_IMPL,
            (*raw).event_loop,
            &raw const state,
        );
        wlr_output_state_finish(&raw mut state);

        (*raw).initial_mode.width = info.width as i32;
        (*raw).initial_mode.height = info.height as i32;
        (*raw).initial_mode.refresh = info.refresh_mhz as i32;
        (*raw).initial_mode.preferred = true;
        wl_list_insert(
            &raw mut (*raw).wlr_output.modes,
            &raw mut (*raw).initial_mode.link,
        );
        (*raw).wlr_output.current_mode = &raw mut (*raw).initial_mode;

        wlr_output_set_name(&raw mut (*raw).wlr_output, c"ASL-1".as_ptr());
        wlr_output_set_description(&raw mut (*raw).wlr_output, c"ASL Virtual Display".as_ptr());
        (*raw).wlr_output.make = libc::strdup(c"ASL".as_ptr());
        (*raw).wlr_output.model = libc::strdup(c"Virtual Display".as_ptr());

        (*raw).commit_listener.notify = Some(handle_output_commit_reset_age);
        wl_signal_add(
            &raw mut (*raw).wlr_output.events.commit,
            &raw mut (*raw).commit_listener,
        );
        (*raw).headless_timer =
            wl_event_loop_add_timer((*raw).event_loop, Some(handle_headless_timer), raw.cast());
        raw
    }
}

/// Destroys an `AslOutput` via `wlr_output_destroy`.
///
/// # Safety
/// `output` must be null or a live `AslOutput` created by `create_output`.
pub(crate) unsafe fn destroy_output(output: *mut AslOutput) {
    if !output.is_null() {
        // SAFETY: triggers `asl_output_impl_destroy` which frees `output`.
        unsafe {
            wlr_output_destroy(&raw mut (*output).wlr_output);
        }
    }
}

/// Returns the embedded `wlr_output` pointer.
///
/// # Safety
/// `output` must be a valid `AslOutput` pointer.
pub(crate) unsafe fn output_wlr(output: *mut AslOutput) -> *mut wlr_output {
    // SAFETY: caller guarantees `output` is valid.
    unsafe { &raw mut (*output).wlr_output }
}

pub(crate) fn on_frame_done(data: *mut c_void, frame_seq: u64, vsync_time_ns: u64) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` is the `AslOutput` pointer registered in `AslBackend`.
    unsafe {
        let out = &mut *data.cast::<AslOutput>();
        release_frame_buffers(&mut out.displayed_bufs);
        if out.in_flight && frame_seq >= out.inflight_seq {
            out.displayed_bufs = mem::take(&mut out.inflight_bufs);
            out.in_flight = false;

            let when = crate::sys::timespec {
                tv_sec: (vsync_time_ns / 1_000_000_000) as _,
                tv_nsec: (vsync_time_ns % 1_000_000_000) as _,
            };
            let refresh_ns = if out.wlr_output.refresh > 0 {
                (1_000_000_000_000i64 / i64::from(out.wlr_output.refresh)) as c_int
            } else {
                16_666_667
            };
            let mut present = wlr_output_event_present {
                output: ptr::null_mut(),
                commit_seq: out.inflight_commit_seq,
                presented: true,
                when,
                seq: frame_seq as c_uint,
                refresh: refresh_ns,
                flags: WLR_OUTPUT_PRESENT_VSYNC
                    | WLR_OUTPUT_PRESENT_HW_CLOCK
                    | WLR_OUTPUT_PRESENT_HW_COMPLETION
                    | WLR_OUTPUT_PRESENT_ZERO_COPY,
            };
            wlr_output_send_present(&raw mut out.wlr_output, &raw mut present);
        }
        if out.visible && out.wlr_output.enabled {
            wlr_output_send_frame(&raw mut out.wlr_output);
        }
    }
}

pub(crate) fn on_configure(
    data: *mut c_void,
    width: u32,
    height: u32,
    refresh_mhz: u32,
    scale: f32,
) {
    if data.is_null() || width == 0 || height == 0 {
        return;
    }
    // SAFETY: `data` is the `AslOutput` pointer registered in `AslBackend`.
    unsafe {
        let out = &mut *data.cast::<AslOutput>();
        let mut state: wlr_output_state = mem::zeroed();
        wlr_output_state_init(&raw mut state);
        wlr_output_state_set_custom_mode(
            &raw mut state,
            width as i32,
            height as i32,
            if refresh_mhz != 0 {
                refresh_mhz as i32
            } else {
                60_000
            },
        );
        if scale > 0.0 {
            wlr_output_state_set_scale(&raw mut state, scale);
        }
        wlr_output_send_request_state(&raw mut out.wlr_output, &raw const state);
        wlr_output_state_finish(&raw mut state);
    }
}

pub(crate) fn on_visibility(data: *mut c_void, visible: bool) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` is the `AslOutput` pointer registered in `AslBackend`.
    unsafe {
        let out = &mut *data.cast::<AslOutput>();
        let became_visible = visible && !out.visible;
        out.visible = visible;
        if visible {
            wl_event_source_timer_update(out.headless_timer, 0);
            if became_visible && out.wlr_output.enabled {
                wlr_output_update_needs_frame(&raw mut out.wlr_output);
                wlr_output_send_frame(&raw mut out.wlr_output);
            }
        }
    }
}

unsafe fn release_frame_buffers(bufs: &mut Vec<*mut wlr_buffer>) {
    for buf in bufs.drain(..) {
        // SAFETY: each entry was locked with `wlr_buffer_lock`.
        unsafe {
            wlr_buffer_unlock(buf);
        }
    }
}

unsafe fn wait_buffers_fences(bufs: &[*mut wlr_buffer]) {
    for &buf in bufs {
        // SAFETY: `buf` is a locked `wlr_buffer` owned by the current frame.
        unsafe {
            let mut attribs: wlr_dmabuf_attributes = mem::zeroed();
            if wlr_buffer_get_dmabuf(buf, &raw mut attribs) && attribs.n_planes >= 1 {
                wait_dmabuf_fence(attribs.fd[0]);
            }
        }
    }
}

unsafe fn commit_scene_buffer(out: &mut AslOutput, buffer: *mut wlr_buffer) -> bool {
    // SAFETY: `buffer` is a valid `wlr_buffer` checked by `asl_output_test`.
    unsafe {
        let mut next_bufs: Vec<*mut wlr_buffer> = Vec::new();
        let direct_layer;
        let layers: &[ComposeLayer];

        let sc_buf = swapchain_buffer_from_wlr(buffer);
        if !sc_buf.is_null() {
            let sc = &mut *sc_buf;
            layers = &sc.layers;
            next_bufs = mem::take(&mut sc.retained);
        } else {
            let mut attribs: wlr_dmabuf_attributes = mem::zeroed();
            if !wlr_buffer_get_dmabuf(buffer, &raw mut attribs) || attribs.n_planes < 1 {
                return false;
            }
            let Some(cb_handle) = import_dmabuf_cb_handle(out.drm_fd, attribs.fd[0]) else {
                return false;
            };
            direct_layer = [ComposeLayer {
                cb_handle,
                compose_mode: compose_mode(ComposeMode::Device),
                dst_left: 0,
                dst_top: 0,
                dst_right: out.wlr_output.width,
                dst_bottom: out.wlr_output.height,
                src_left: 0.0,
                src_top: 0.0,
                src_right: (*buffer).width as f32,
                src_bottom: (*buffer).height as f32,
                blend_mode: blend_mode(BlendMode::None),
                alpha: 1.0,
                color_rgba: 0,
                transform: ASL_TRANSFORM_NONE,
                direct_scanout: true,
            }];
            layers = &direct_layer;
            next_bufs.push(wlr_buffer_lock(buffer));
        }

        wait_buffers_fences(&next_bufs);

        if !out.visible {
            release_frame_buffers(&mut out.displayed_bufs);
            release_frame_buffers(&mut out.inflight_bufs);
            out.displayed_bufs = next_bufs;

            let mut present = wlr_output_event_present {
                output: ptr::null_mut(),
                commit_seq: out.wlr_output.commit_seq.wrapping_add(1),
                presented: false,
                when: mem::zeroed(),
                seq: 0,
                refresh: 0,
                flags: 0,
            };
            wlr_output_send_present(&raw mut out.wlr_output, &raw mut present);
            wl_event_source_timer_update(out.headless_timer, ASL_HEADLESS_FRAME_MS);
            return true;
        }

        out.next_frame_seq = out.next_frame_seq.wrapping_add(1);
        let seq = out.next_frame_seq;
        if !(*out.ctrl).present_scene(seq, layers) {
            release_frame_buffers(&mut next_bufs);
            return false;
        }

        release_frame_buffers(&mut out.inflight_bufs);
        out.inflight_bufs = next_bufs;
        out.inflight_seq = seq;
        out.inflight_commit_seq = out.wlr_output.commit_seq.wrapping_add(1);
        out.in_flight = true;
        true
    }
}

unsafe extern "C" fn handle_headless_timer(data: *mut c_void) -> c_int {
    // SAFETY: `data` is the pinned `AslOutput` registered with `headless_timer`.
    unsafe {
        let out = &mut *data.cast::<AslOutput>();
        if !out.visible && out.wlr_output.enabled {
            wlr_output_send_frame(&raw mut out.wlr_output);
        }
    }
    0
}

unsafe extern "C" fn handle_output_commit_reset_age(
    listener: *mut wl_listener,
    _data: *mut c_void,
) {
    // SAFETY: `listener` is `commit_listener` inside a live `AslOutput`.
    unsafe {
        let out = &mut *container_of!(listener, AslOutput, commit_listener);
        let sc = out.wlr_output.swapchain;
        if sc.is_null() {
            return;
        }
        // Host CompositorGl re-composes the full frame into its target ColorBuffer on every
        // PresentScene; dropping the swapchain marks the in-flight buffer dropped so it is
        // evicted from wlr_damage_ring on unlock, causing wlr_scene to emit the full layer stack
        // on the next frame without scheduling extra redraws.
        wlr_swapchain_destroy(sc);
        out.wlr_output.swapchain = ptr::null_mut();
    }
}

unsafe extern "C" fn asl_output_test(
    wlr_output: *mut wlr_output,
    state: *const wlr_output_state,
) -> bool {
    // SAFETY: `wlr_output` and `state` are valid wlroots pointers for this callback.
    unsafe {
        let st = &*state;
        let unsupported = WLR_OUTPUT_STATE_GAMMA_LUT | WLR_OUTPUT_STATE_ADAPTIVE_SYNC_ENABLED;
        if (st.committed & unsupported) != 0 {
            return false;
        }
        if (st.committed & WLR_OUTPUT_STATE_BUFFER) != 0 && !st.buffer.is_null() {
            if !swapchain_buffer_from_wlr(st.buffer).is_null() {
                return true;
            }
            let mut attribs: wlr_dmabuf_attributes = mem::zeroed();
            if wlr_buffer_get_dmabuf(st.buffer, &raw mut attribs)
                && attribs.n_planes >= 1
                && attribs.fd[0] >= 0
                && (attribs.modifier == DRM_MOD_LINEAR || attribs.modifier == DRM_MOD_INVALID)
                && (*st.buffer).width == (*wlr_output).width
                && (*st.buffer).height == (*wlr_output).height
            {
                return true;
            }
            return false;
        }
        true
    }
}

unsafe extern "C" fn asl_output_commit(
    wlr_output: *mut wlr_output,
    state: *const wlr_output_state,
) -> bool {
    // SAFETY: `wlr_output` is embedded inside a live `AslOutput`.
    unsafe {
        let out = &mut *container_of!(wlr_output, AslOutput, wlr_output);
        if !asl_output_test(wlr_output, state) {
            return false;
        }
        let st = &*state;
        if (st.committed & WLR_OUTPUT_STATE_BUFFER) != 0 && !st.buffer.is_null() {
            return commit_scene_buffer(out, st.buffer);
        }
        true
    }
}

unsafe extern "C" fn asl_output_impl_destroy(wlr_output: *mut wlr_output) {
    // SAFETY: `wlr_output` is embedded in a `Box<AslOutput>`.
    unsafe {
        let raw = container_of!(wlr_output, AslOutput, wlr_output);
        let mut out = Box::from_raw(raw);
        wl_list_remove(&raw mut out.commit_listener.link);
        if !out.headless_timer.is_null() {
            wl_event_source_remove(out.headless_timer);
        }
        release_frame_buffers(&mut out.inflight_bufs);
        release_frame_buffers(&mut out.displayed_bufs);
        close_if_valid(out.drm_fd);
    }
}
