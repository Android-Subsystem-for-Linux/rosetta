//! `wlr_seat` bridge for bidirectional `wl_data_device` clipboard sync, native
//! `zwp_text_input_v3` IME composition/commit, and pointer-lock notifications.

use crate::{
    control::{RosettaControl, close_if_valid},
    proto::ImeCommit,
    sys::{
        WL_EVENT_ERROR, WL_EVENT_HANGUP, WL_EVENT_READABLE, container_of, wl_array_add, wl_display,
        wl_display_get_event_loop, wl_display_next_serial, wl_event_loop, wl_event_loop_add_fd,
        wl_event_source, wl_event_source_remove, wl_list, wl_list_init, wl_list_insert,
        wl_list_remove, wl_listener, wl_resource_get_client, wl_signal_add, wlr_data_source,
        wlr_data_source_impl, wlr_data_source_init, wlr_data_source_send, wlr_seat,
        wlr_seat_keyboard_focus_change_event, wlr_seat_set_selection, wlr_text_input_manager_v3,
        wlr_text_input_manager_v3_create, wlr_text_input_v3, wlr_text_input_v3_send_commit_string,
        wlr_text_input_v3_send_delete_surrounding_text, wlr_text_input_v3_send_done,
        wlr_text_input_v3_send_enter, wlr_text_input_v3_send_leave,
        wlr_text_input_v3_send_preedit_string,
    },
};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    mem,
    os::fd::RawFd,
    ptr,
};

const MAX_CLIPBOARD_BYTES: usize = 128 * 1024;

#[repr(C)]
struct RosettaDataSource {
    base: wlr_data_source,
    bytes: Vec<u8>,
}

struct ClipboardReader {
    bridge: *mut RosettaSeatBridge,
    fd: RawFd,
    source: *mut wl_event_source,
    mime_type: String,
    buf: Vec<u8>,
}

#[repr(C)]
struct TrackedTextInput {
    bridge: *mut RosettaSeatBridge,
    ti: *mut wlr_text_input_v3,
    link: wl_list,
    enable: wl_listener,
    commit: wl_listener,
    disable: wl_listener,
    destroy: wl_listener,
}

#[repr(C)]
struct RosettaSeatBridge {
    display: *mut wl_display,
    event_loop: *mut wl_event_loop,
    seat: *mut wlr_seat,
    ctrl: *mut RosettaControl,
    ti_mgr: *mut wlr_text_input_manager_v3,
    text_inputs: wl_list,
    ti_new: wl_listener,
    seat_destroy: wl_listener,
    set_selection: wl_listener,
    kbd_focus: wl_listener,
    reader: *mut ClipboardReader,
    ime_active_sent: bool,
}

// Wayland compositors run single-threaded on the `wl_event_loop` thread; `g_bridge` mirrors the
// process-global seat bridge attached via `wlr_seat_create` interposition.
static mut G_BRIDGE: RosettaSeatBridge = RosettaSeatBridge {
    display: ptr::null_mut(),
    event_loop: ptr::null_mut(),
    seat: ptr::null_mut(),
    ctrl: ptr::null_mut(),
    ti_mgr: ptr::null_mut(),
    text_inputs: wl_list {
        prev: ptr::null_mut(),
        next: ptr::null_mut(),
    },
    ti_new: wl_listener {
        link: wl_list {
            prev: ptr::null_mut(),
            next: ptr::null_mut(),
        },
        notify: None,
    },
    seat_destroy: wl_listener {
        link: wl_list {
            prev: ptr::null_mut(),
            next: ptr::null_mut(),
        },
        notify: None,
    },
    set_selection: wl_listener {
        link: wl_list {
            prev: ptr::null_mut(),
            next: ptr::null_mut(),
        },
        notify: None,
    },
    kbd_focus: wl_listener {
        link: wl_list {
            prev: ptr::null_mut(),
            next: ptr::null_mut(),
        },
        notify: None,
    },
    reader: ptr::null_mut(),
    ime_active_sent: false,
};

static ROSETTA_DATA_SOURCE_IMPL: wlr_data_source_impl = wlr_data_source_impl {
    accept: None,
    send: Some(rosetta_source_send),
    dnd_drop: None,
    dnd_finish: None,
    dnd_action: None,
    destroy: Some(rosetta_source_destroy),
};

/// Updates the control channel pointer used by the seat bridge.
///
/// # Safety
/// Must be called on the compositor's main Wayland thread.
pub(crate) unsafe fn set_control(ctrl: *mut RosettaControl) {
    // SAFETY: single-threaded Wayland event loop access to `G_BRIDGE`.
    unsafe {
        let b = &raw mut G_BRIDGE;
        (*b).ctrl = ctrl;
        if ctrl.is_null() {
            cancel_clipboard_reader(b);
            (*b).ime_active_sent = false;
        }
    }
}

/// Attaches clipboard and `zwp_text_input_v3` listeners to `seat`.
///
/// # Safety
/// `display` and `seat` must be valid pointers on the compositor's main Wayland thread.
pub(crate) unsafe fn attach_seat(display: *mut wl_display, seat: *mut wlr_seat) {
    if display.is_null() || seat.is_null() {
        return;
    }
    // SAFETY: single-threaded Wayland event loop access to `G_BRIDGE`.
    unsafe {
        let b = &raw mut G_BRIDGE;
        if (*b).seat == seat {
            return;
        }
        (*b).display = display;
        (*b).event_loop = wl_display_get_event_loop(display);
        (*b).seat = seat;
        wl_list_init(&raw mut (*b).text_inputs);

        (*b).seat_destroy.notify = Some(handle_seat_destroy);
        wl_signal_add(&raw mut (*seat).events.destroy, &raw mut (*b).seat_destroy);
        (*b).set_selection.notify = Some(handle_set_selection);
        wl_signal_add(
            &raw mut (*seat).events.set_selection,
            &raw mut (*b).set_selection,
        );
        (*b).kbd_focus.notify = Some(handle_kbd_focus_change);
        wl_signal_add(
            &raw mut (*seat).keyboard_state.events.focus_change,
            &raw mut (*b).kbd_focus,
        );

        (*b).ti_mgr = wlr_text_input_manager_v3_create(display);
        if !(*b).ti_mgr.is_null() {
            (*b).ti_new.notify = Some(handle_new_text_input);
            wl_signal_add(
                &raw mut (*(*b).ti_mgr).events.text_input,
                &raw mut (*b).ti_new,
            );
        }
    }
}

pub(crate) fn on_clipboard(_data: *mut c_void, mime_type: &str, bytes: &[u8]) {
    if mime_type.is_empty() || bytes.is_empty() || bytes.len() > MAX_CLIPBOARD_BYTES {
        return;
    }
    // SAFETY: invoked on the Wayland event loop thread via `RosettaControl`.
    unsafe {
        let b = &raw mut G_BRIDGE;
        if (*b).seat.is_null() || (*b).display.is_null() {
            return;
        }
        let src = Box::new(RosettaDataSource {
            base: mem::zeroed(),
            bytes: bytes.to_vec(),
        });
        let raw = Box::into_raw(src);
        wlr_data_source_init(&raw mut (*raw).base, &raw const ROSETTA_DATA_SOURCE_IMPL);
        add_mime_type(&raw mut (*raw).base, mime_type);
        if mime_type.starts_with("text/plain") {
            if mime_type != "text/plain;charset=utf-8" {
                add_mime_type(&raw mut (*raw).base, "text/plain;charset=utf-8");
            }
            if mime_type != "text/plain" {
                add_mime_type(&raw mut (*raw).base, "text/plain");
            }
            add_mime_type(&raw mut (*raw).base, "UTF8_STRING");
        }
        let serial = wl_display_next_serial((*b).display);
        wlr_seat_set_selection((*b).seat, &raw mut (*raw).base, serial);
    }
}

pub(crate) fn on_ime_commit(_data: *mut c_void, commit: &ImeCommit) {
    // SAFETY: invoked on the Wayland event loop thread via `RosettaControl`.
    unsafe {
        let ti = find_active_text_input(&raw mut G_BRIDGE);
        if ti.is_null() {
            return;
        }
        if commit.delete_before > 0 || commit.delete_after > 0 {
            wlr_text_input_v3_send_delete_surrounding_text(
                ti,
                commit.delete_before.max(0) as u32,
                commit.delete_after.max(0) as u32,
            );
        }
        if commit.clear_preedit {
            wlr_text_input_v3_send_preedit_string(ti, ptr::null(), 0, 0);
        } else if !commit.preedit_text.is_empty()
            && let Ok(cstr) = CString::new(commit.preedit_text.as_str())
        {
            let plen = commit.preedit_text.len() as i32;
            wlr_text_input_v3_send_preedit_string(ti, cstr.as_ptr(), plen, plen);
        }
        if !commit.commit_text.is_empty()
            && let Ok(cstr) = CString::new(commit.commit_text.as_str())
        {
            wlr_text_input_v3_send_commit_string(ti, cstr.as_ptr());
        }
        wlr_text_input_v3_send_done(ti);
    }
}

/// Forwards pointer-lock state changes to Android `DisplayRole`.
///
/// # Safety
/// Must be called on the compositor's main Wayland thread.
pub(crate) unsafe fn on_pointer_lock(locked: bool) {
    // SAFETY: single-threaded Wayland event loop access to `G_BRIDGE`.
    unsafe {
        let ctrl = ptr::addr_of!(G_BRIDGE.ctrl).read();
        if !ctrl.is_null() {
            (*ctrl).send_pointer_lock(locked);
        }
    }
}

unsafe fn add_mime_type(source: *mut wlr_data_source, mime: &str) {
    let Ok(cstr) = CString::new(mime) else {
        return;
    };
    // SAFETY: `source.mime_types` is a `wl_array` of `char*` freed by `wlr_data_source_destroy`.
    unsafe {
        let slot = wl_array_add(&raw mut (*source).mime_types, mem::size_of::<*mut c_char>())
            .cast::<*mut c_char>();
        if !slot.is_null() {
            *slot = libc::strdup(cstr.as_ptr());
        }
    }
}

unsafe fn cancel_clipboard_reader(b: *mut RosettaSeatBridge) {
    // SAFETY: `b` owns `reader` exclusively.
    unsafe {
        let raw = (*b).reader;
        if raw.is_null() {
            return;
        }
        (*b).reader = ptr::null_mut();
        let reader = Box::from_raw(raw);
        if !reader.source.is_null() {
            wl_event_source_remove(reader.source);
        }
        close_if_valid(reader.fd);
    }
}

unsafe fn pick_text_mime(source: *mut wlr_data_source) -> Option<String> {
    // SAFETY: `source.mime_types` is a `wl_array` of NUL-terminated `*const c_char`.
    unsafe {
        let arr = &(*source).mime_types;
        let count = arr.size / mem::size_of::<*const c_char>();
        let entries = arr.data.cast::<*const c_char>();
        let mut fallback: Option<String> = None;
        for i in 0..count {
            let ptr = *entries.add(i);
            if ptr.is_null() {
                continue;
            }
            let Ok(s) = CStr::from_ptr(ptr).to_str() else {
                continue;
            };
            if s == "text/plain;charset=utf-8" {
                return Some(s.to_owned());
            }
            if s == "text/plain" || s == "UTF8_STRING" {
                fallback = Some(s.to_owned());
            }
        }
        fallback
    }
}

unsafe fn find_active_text_input(b: *mut RosettaSeatBridge) -> *mut wlr_text_input_v3 {
    // SAFETY: walking the intrusive `wl_list` of live `TrackedTextInput` nodes.
    unsafe {
        if (*b).seat.is_null() {
            return ptr::null_mut();
        }
        let focused = (*(*b).seat).keyboard_state.focused_surface;
        let head = &raw mut (*b).text_inputs;
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let item = container_of!(cur, TrackedTextInput, link);
            let ti = (*item).ti;
            if (*ti).current_enabled && (focused.is_null() || (*ti).focused_surface == focused) {
                return ti;
            }
            cur = (*cur).next;
        }
        ptr::null_mut()
    }
}

unsafe fn publish_ime_state(b: *mut RosettaSeatBridge) {
    // SAFETY: `b` is valid on the Wayland event loop thread.
    unsafe {
        if (*b).ctrl.is_null() {
            return;
        }
        let ti = find_active_text_input(b);
        if !ti.is_null() {
            let rect = (*ti).current.cursor_rectangle;
            (*b).ime_active_sent = true;
            (*(*b).ctrl).send_ime_state(true, rect.x, rect.y, rect.width, rect.height);
        } else if (*b).ime_active_sent {
            (*b).ime_active_sent = false;
            (*(*b).ctrl).send_ime_state(false, 0, 0, 0, 0);
        }
    }
}

unsafe extern "C" fn rosetta_source_send(
    wlr_source: *mut wlr_data_source,
    _mime_type: *const c_char,
    fd: i32,
) {
    // SAFETY: `wlr_source` is embedded inside a live `RosettaDataSource`.
    unsafe {
        let src = &*container_of!(wlr_source, RosettaDataSource, base);
        let mut off = 0usize;
        while off < src.bytes.len() {
            let n = libc::write(fd, src.bytes[off..].as_ptr().cast(), src.bytes.len() - off);
            if n > 0 {
                off += n as usize;
            } else if n < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                continue;
            } else {
                break;
            }
        }
        close_if_valid(fd);
    }
}

unsafe extern "C" fn rosetta_source_destroy(wlr_source: *mut wlr_data_source) {
    // SAFETY: `wlr_source` is embedded inside a `Box<RosettaDataSource>`.
    unsafe {
        let raw = container_of!(wlr_source, RosettaDataSource, base);
        drop(Box::from_raw(raw));
    }
}

unsafe extern "C" fn on_clipboard_pipe_readable(fd: c_int, mask: u32, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the active `ClipboardReader` owned by `G_BRIDGE`.
    unsafe {
        let r = &mut *data.cast::<ClipboardReader>();
        let b = r.bridge;
        let mut chunk = [0u8; 4096];
        loop {
            let remaining = MAX_CLIPBOARD_BYTES.saturating_sub(r.buf.len());
            if remaining == 0 {
                break;
            }
            let want = remaining.min(chunk.len());
            let n = libc::read(fd, chunk.as_mut_ptr().cast(), want);
            if n > 0 {
                r.buf.extend_from_slice(&chunk[..n as usize]);
                continue;
            }
            if n < 0 {
                let err = std::io::Error::last_os_error().raw_os_error();
                if err == Some(libc::EINTR) {
                    continue;
                }
                if (err == Some(libc::EAGAIN) || err == Some(libc::EWOULDBLOCK))
                    && (mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR)) == 0
                {
                    return 0;
                }
            }
            break;
        }
        if !(*b).ctrl.is_null() && !r.buf.is_empty() {
            (*(*b).ctrl).send_clipboard(&r.mime_type, &r.buf);
        }
        cancel_clipboard_reader(b);
    }
    0
}

unsafe extern "C" fn handle_set_selection(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `set_selection` inside `G_BRIDGE`.
    unsafe {
        let b = container_of!(listener, RosettaSeatBridge, set_selection);
        if (*b).seat.is_null() || (*b).ctrl.is_null() {
            return;
        }
        let src = (*(*b).seat).selection_source;
        if src.is_null() || (*src).impl_ == &raw const ROSETTA_DATA_SOURCE_IMPL {
            return;
        }
        let Some(mime) = pick_text_mime(src) else {
            return;
        };
        let Ok(mime_cstr) = CString::new(mime.as_str()) else {
            return;
        };

        let mut fds = [-1 as RawFd; 2];
        if libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) < 0 {
            return;
        }
        cancel_clipboard_reader(b);
        let normalized_mime = if mime == "UTF8_STRING" {
            "text/plain;charset=utf-8".to_owned()
        } else {
            mime
        };
        let reader = Box::new(ClipboardReader {
            bridge: b,
            fd: fds[0],
            source: ptr::null_mut(),
            mime_type: normalized_mime,
            buf: Vec::new(),
        });
        let raw = Box::into_raw(reader);
        let source = wl_event_loop_add_fd(
            (*b).event_loop,
            fds[0],
            WL_EVENT_READABLE,
            Some(on_clipboard_pipe_readable),
            raw.cast(),
        );
        if source.is_null() {
            close_if_valid(fds[0]);
            close_if_valid(fds[1]);
            drop(Box::from_raw(raw));
            return;
        }
        (*raw).source = source;
        (*b).reader = raw;
        wlr_data_source_send(src, mime_cstr.as_ptr(), fds[1]);
    }
}

unsafe extern "C" fn handle_ti_enable(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `enable` inside a live `TrackedTextInput`.
    unsafe {
        let item = container_of!(listener, TrackedTextInput, enable);
        publish_ime_state((*item).bridge);
    }
}

unsafe extern "C" fn handle_ti_commit(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `commit` inside a live `TrackedTextInput`.
    unsafe {
        let item = container_of!(listener, TrackedTextInput, commit);
        publish_ime_state((*item).bridge);
    }
}

unsafe extern "C" fn handle_ti_disable(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `disable` inside a live `TrackedTextInput`.
    unsafe {
        let item = container_of!(listener, TrackedTextInput, disable);
        publish_ime_state((*item).bridge);
    }
}

unsafe extern "C" fn handle_ti_destroy(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `destroy` inside a `Box<TrackedTextInput>`.
    unsafe {
        let raw = container_of!(listener, TrackedTextInput, destroy);
        let b = (*raw).bridge;
        wl_list_remove(&raw mut (*raw).enable.link);
        wl_list_remove(&raw mut (*raw).commit.link);
        wl_list_remove(&raw mut (*raw).disable.link);
        wl_list_remove(&raw mut (*raw).destroy.link);
        wl_list_remove(&raw mut (*raw).link);
        drop(Box::from_raw(raw));
        publish_ime_state(b);
    }
}

unsafe extern "C" fn handle_new_text_input(listener: *mut wl_listener, data: *mut c_void) {
    // SAFETY: `listener` is `ti_new` inside `G_BRIDGE` and `data` is `*mut wlr_text_input_v3`.
    unsafe {
        let b = container_of!(listener, RosettaSeatBridge, ti_new);
        let ti = data.cast::<wlr_text_input_v3>();
        let item = Box::new(TrackedTextInput {
            bridge: b,
            ti,
            link: mem::zeroed(),
            enable: mem::zeroed(),
            commit: mem::zeroed(),
            disable: mem::zeroed(),
            destroy: mem::zeroed(),
        });
        let raw = Box::into_raw(item);
        (*raw).enable.notify = Some(handle_ti_enable);
        (*raw).commit.notify = Some(handle_ti_commit);
        (*raw).disable.notify = Some(handle_ti_disable);
        (*raw).destroy.notify = Some(handle_ti_destroy);
        wl_signal_add(&raw mut (*ti).events.enable, &raw mut (*raw).enable);
        wl_signal_add(&raw mut (*ti).events.commit, &raw mut (*raw).commit);
        wl_signal_add(&raw mut (*ti).events.disable, &raw mut (*raw).disable);
        wl_signal_add(&raw mut (*ti).events.destroy, &raw mut (*raw).destroy);
        wl_list_insert(&raw mut (*b).text_inputs, &raw mut (*raw).link);

        let focused = if (*b).seat.is_null() {
            ptr::null_mut()
        } else {
            (*(*b).seat).keyboard_state.focused_surface
        };
        if !focused.is_null()
            && wl_resource_get_client((*focused).resource) == wl_resource_get_client((*ti).resource)
        {
            wlr_text_input_v3_send_enter(ti, focused);
        }
    }
}

unsafe extern "C" fn handle_kbd_focus_change(listener: *mut wl_listener, data: *mut c_void) {
    // SAFETY: `listener` is `kbd_focus` inside `G_BRIDGE` and `data` is the focus-change event.
    unsafe {
        let b = container_of!(listener, RosettaSeatBridge, kbd_focus);
        let ev = &*data.cast::<wlr_seat_keyboard_focus_change_event>();
        let new_client = if ev.new_surface.is_null() {
            ptr::null_mut()
        } else {
            wl_resource_get_client((*ev.new_surface).resource)
        };
        let head = &raw mut (*b).text_inputs;
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let item = container_of!(cur, TrackedTextInput, link);
            let ti = (*item).ti;
            if !(*ti).focused_surface.is_null() && (*ti).focused_surface != ev.new_surface {
                wlr_text_input_v3_send_leave(ti);
            }
            if !ev.new_surface.is_null()
                && wl_resource_get_client((*ti).resource) == new_client
                && (*ti).focused_surface != ev.new_surface
            {
                wlr_text_input_v3_send_enter(ti, ev.new_surface);
            }
            cur = (*cur).next;
        }
        publish_ime_state(b);
    }
}

unsafe extern "C" fn handle_seat_destroy(listener: *mut wl_listener, _data: *mut c_void) {
    // SAFETY: `listener` is `seat_destroy` inside `G_BRIDGE`.
    unsafe {
        let b = container_of!(listener, RosettaSeatBridge, seat_destroy);
        cancel_clipboard_reader(b);
        wl_list_remove(&raw mut (*b).seat_destroy.link);
        wl_list_remove(&raw mut (*b).set_selection.link);
        wl_list_remove(&raw mut (*b).kbd_focus.link);
        if !(*b).ti_mgr.is_null() {
            wl_list_remove(&raw mut (*b).ti_new.link);
            (*b).ti_mgr = ptr::null_mut();
        }
        let head = &raw mut (*b).text_inputs;
        let mut cur = (*head).next;
        while !cur.is_null() && cur != head {
            let next = (*cur).next;
            let raw = container_of!(cur, TrackedTextInput, link);
            wl_list_remove(&raw mut (*raw).enable.link);
            wl_list_remove(&raw mut (*raw).commit.link);
            wl_list_remove(&raw mut (*raw).disable.link);
            wl_list_remove(&raw mut (*raw).destroy.link);
            wl_list_remove(&raw mut (*raw).link);
            drop(Box::from_raw(raw));
            cur = next;
        }
        (*b).seat = ptr::null_mut();
        (*b).display = ptr::null_mut();
        (*b).event_loop = ptr::null_mut();
        (*b).ime_active_sent = false;
    }
}
