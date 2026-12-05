//! Non-blocking Linux `input_event` receiver bridging Android pointer, keyboard, and 10-slot
//! multitouch events into wlroots devices.

use crate::{
    control::close_if_valid,
    sys::{
        ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_SLOT, ABS_MT_TRACKING_ID, ABS_X, ABS_Y,
        BTN_LEFT, BTN_TASK, EV_ABS, EV_KEY, EV_REL, EV_SYN, REL_HWHEEL, REL_HWHEEL_HI_RES,
        REL_WHEEL, REL_WHEEL_HI_RES, REL_X, REL_Y, SYN_REPORT, SyncStatic, WL_EVENT_ERROR,
        WL_EVENT_HANGUP, WL_EVENT_READABLE, WL_KEYBOARD_KEY_STATE_PRESSED,
        WL_KEYBOARD_KEY_STATE_RELEASED, WL_POINTER_AXIS_HORIZONTAL_SCROLL,
        WL_POINTER_AXIS_RELATIVE_DIRECTION_IDENTICAL, WL_POINTER_AXIS_SOURCE_WHEEL,
        WL_POINTER_AXIS_VERTICAL_SCROLL, WL_POINTER_BUTTON_STATE_PRESSED,
        WL_POINTER_BUTTON_STATE_RELEASED, WLR_POINTER_AXIS_DISCRETE_STEP, XKB_CONTEXT_NO_FLAGS,
        XKB_KEYMAP_COMPILE_NO_FLAGS, input_event, sock_dir, wl_event_loop, wl_event_loop_add_fd,
        wl_event_source, wl_event_source_remove, wl_signal_emit_mutable, wlr_backend, wlr_keyboard,
        wlr_keyboard_finish, wlr_keyboard_impl, wlr_keyboard_init, wlr_keyboard_key_event,
        wlr_keyboard_notify_key, wlr_keyboard_set_keymap, wlr_pointer, wlr_pointer_axis_event,
        wlr_pointer_button_event, wlr_pointer_finish, wlr_pointer_impl, wlr_pointer_init,
        wlr_pointer_motion_absolute_event, wlr_pointer_motion_event, wlr_touch,
        wlr_touch_cancel_event, wlr_touch_down_event, wlr_touch_finish, wlr_touch_impl,
        wlr_touch_init, wlr_touch_motion_event, wlr_touch_up_event, xkb_context_new,
        xkb_context_unref, xkb_keymap_new_from_names, xkb_keymap_unref,
    },
};
use std::{
    ffi::{c_int, c_void},
    mem,
    os::fd::RawFd,
    ptr,
};

const MAX_TOUCH_SLOTS: usize = 10;
const ABS_MAX_VALUE: f64 = 65535.0;
const INPUT_BATCH_CAPACITY: usize = 64;

#[derive(Clone, Copy)]
struct TouchSlot {
    tracking_id: i32,
    active: bool,
    dirty_down: bool,
    dirty_up: bool,
    dirty_motion: bool,
    dirty_cancel: bool,
    x: f64,
    y: f64,
}

impl Default for TouchSlot {
    fn default() -> Self {
        Self {
            tracking_id: -1,
            active: false,
            dirty_down: false,
            dirty_up: false,
            dirty_motion: false,
            dirty_cancel: false,
            x: 0.0,
            y: 0.0,
        }
    }
}

pub(crate) struct AslInput {
    fd: RawFd,
    backend: *mut wlr_backend,
    fd_source: *mut wl_event_source,
    pointer: wlr_pointer,
    keyboard: wlr_keyboard,
    touch: wlr_touch,
    pointer_dirty: bool,
    abs_x_seen: bool,
    abs_y_seen: bool,
    abs_x: f64,
    abs_y: f64,
    current_slot: usize,
    slots: [TouchSlot; MAX_TOUCH_SLOTS],
}

static ASL_POINTER_IMPL: SyncStatic<wlr_pointer_impl> = SyncStatic(wlr_pointer_impl {
    name: c"asl-pointer".as_ptr(),
});

static ASL_KEYBOARD_IMPL: SyncStatic<wlr_keyboard_impl> = SyncStatic(wlr_keyboard_impl {
    name: c"asl-keyboard".as_ptr(),
    led_update: None,
});

static ASL_TOUCH_IMPL: SyncStatic<wlr_touch_impl> = SyncStatic(wlr_touch_impl {
    name: c"asl-touch".as_ptr(),
});

/// Creates virtual pointer/keyboard/touch devices and connects `<sock_dir>/input`.
///
/// # Safety
/// `event_loop` and `backend` must outlive the returned `AslInput`.
pub(crate) unsafe fn create_input(
    event_loop: *mut wl_event_loop,
    backend: *mut wlr_backend,
) -> *mut AslInput {
    let fd = connect_input_socket();
    // SAFETY: wlroots input structs are initialized immediately below.
    let input = Box::new(AslInput {
        fd,
        backend,
        fd_source: ptr::null_mut(),
        pointer: unsafe { mem::zeroed() },
        keyboard: unsafe { mem::zeroed() },
        touch: unsafe { mem::zeroed() },
        pointer_dirty: false,
        abs_x_seen: false,
        abs_y_seen: false,
        abs_x: 0.0,
        abs_y: 0.0,
        current_slot: 0,
        slots: [TouchSlot::default(); MAX_TOUCH_SLOTS],
    });
    let raw = Box::into_raw(input);

    // SAFETY: `raw` is heap-pinned until `destroy_input` frees it.
    unsafe {
        wlr_pointer_init(
            &raw mut (*raw).pointer,
            &raw const ASL_POINTER_IMPL.0,
            c"asl-pointer".as_ptr(),
        );
        wlr_keyboard_init(
            &raw mut (*raw).keyboard,
            &raw const ASL_KEYBOARD_IMPL.0,
            c"asl-keyboard".as_ptr(),
        );
        wlr_touch_init(
            &raw mut (*raw).touch,
            &raw const ASL_TOUCH_IMPL.0,
            c"asl-touch".as_ptr(),
        );

        let xkb_ctx = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
        if !xkb_ctx.is_null() {
            let keymap =
                xkb_keymap_new_from_names(xkb_ctx, ptr::null(), XKB_KEYMAP_COMPILE_NO_FLAGS);
            if !keymap.is_null() {
                wlr_keyboard_set_keymap(&raw mut (*raw).keyboard, keymap);
                xkb_keymap_unref(keymap);
            }
            xkb_context_unref(xkb_ctx);
        }

        if (*raw).fd >= 0 {
            (*raw).fd_source = wl_event_loop_add_fd(
                event_loop,
                (*raw).fd,
                WL_EVENT_READABLE,
                Some(on_input_readable),
                raw.cast(),
            );
        }
        raw
    }
}

/// Announces pointer, keyboard, and touch devices on the backend's `new_input` signal.
///
/// # Safety
/// `input` must be null or a valid `AslInput`.
pub(crate) unsafe fn emit_input_devices(input: *mut AslInput) {
    if input.is_null() {
        return;
    }
    // SAFETY: `input` and its embedded devices are initialized and pinned.
    unsafe {
        let inp = &mut *input;
        let sig = &raw mut (*inp.backend).events.new_input;
        wl_signal_emit_mutable(sig, (&raw mut inp.pointer.base).cast());
        wl_signal_emit_mutable(sig, (&raw mut inp.keyboard.base).cast());
        wl_signal_emit_mutable(sig, (&raw mut inp.touch.base).cast());
    }
}

/// Destroys an `AslInput` allocated by `create_input`.
///
/// # Safety
/// `input` must be null or a valid pointer returned by `create_input`.
pub(crate) unsafe fn destroy_input(input: *mut AslInput) {
    if input.is_null() {
        return;
    }
    // SAFETY: caller transfers sole ownership of `input`.
    unsafe {
        let mut inp = Box::from_raw(input);
        if !inp.fd_source.is_null() {
            wl_event_source_remove(inp.fd_source);
        }
        close_if_valid(inp.fd);
        wlr_touch_finish(&raw mut inp.touch);
        wlr_keyboard_finish(&raw mut inp.keyboard);
        wlr_pointer_finish(&raw mut inp.pointer);
    }
}

fn event_time_msec(ev: &input_event) -> u32 {
    if ev.time.tv_sec != 0 || ev.time.tv_usec != 0 {
        return ((ev.time.tv_sec as u64).wrapping_mul(1000) + (ev.time.tv_usec as u64) / 1000)
            as u32;
    }
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid stack `timespec` for `CLOCK_MONOTONIC`.
    unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &raw mut ts);
    }
    ((ts.tv_sec as u64).wrapping_mul(1000) + (ts.tv_nsec as u64) / 1_000_000) as u32
}

unsafe fn handle_key_event(inp: &mut AslInput, ev: &input_event, time_msec: u32) {
    let code = u32::from(ev.code);
    // SAFETY: `inp.pointer` and `inp.keyboard` are initialized wlroots devices.
    unsafe {
        if (BTN_LEFT..=BTN_TASK).contains(&code) {
            let mut btn = wlr_pointer_button_event {
                pointer: &raw mut inp.pointer,
                time_msec,
                button: code,
                state: if ev.value != 0 {
                    WL_POINTER_BUTTON_STATE_PRESSED
                } else {
                    WL_POINTER_BUTTON_STATE_RELEASED
                },
            };
            wl_signal_emit_mutable(&raw mut inp.pointer.events.button, (&raw mut btn).cast());
            inp.pointer_dirty = true;
            return;
        }
        let mut key = wlr_keyboard_key_event {
            time_msec,
            keycode: code,
            update_state: true,
            state: if ev.value != 0 {
                WL_KEYBOARD_KEY_STATE_PRESSED
            } else {
                WL_KEYBOARD_KEY_STATE_RELEASED
            },
        };
        wlr_keyboard_notify_key(&raw mut inp.keyboard, &raw mut key);
    }
}

unsafe fn handle_rel_event(inp: &mut AslInput, ev: &input_event, time_msec: u32) {
    let code = u32::from(ev.code);
    // SAFETY: `inp.pointer` is an initialized wlroots pointer device.
    unsafe {
        if code == REL_X || code == REL_Y {
            let dx = if code == REL_X {
                f64::from(ev.value)
            } else {
                0.0
            };
            let dy = if code == REL_Y {
                f64::from(ev.value)
            } else {
                0.0
            };
            let mut motion = wlr_pointer_motion_event {
                pointer: &raw mut inp.pointer,
                time_msec,
                delta_x: dx,
                delta_y: dy,
                unaccel_dx: dx,
                unaccel_dy: dy,
            };
            wl_signal_emit_mutable(&raw mut inp.pointer.events.motion, (&raw mut motion).cast());
            inp.pointer_dirty = true;
            return;
        }

        if matches!(
            code,
            REL_WHEEL | REL_HWHEEL | REL_WHEEL_HI_RES | REL_HWHEEL_HI_RES
        ) {
            let horiz = code == REL_HWHEEL || code == REL_HWHEEL_HI_RES;
            let hires = code == REL_WHEEL_HI_RES || code == REL_HWHEEL_HI_RES;
            let step = WLR_POINTER_AXIS_DISCRETE_STEP as i32;
            let mut discrete = if hires {
                ev.value
            } else {
                ev.value.saturating_mul(step)
            };
            // Linux positive REL_WHEEL scrolls up; Wayland positive vertical axis scrolls down.
            if !horiz {
                discrete = -discrete;
            }
            let mut axis = wlr_pointer_axis_event {
                pointer: &raw mut inp.pointer,
                time_msec,
                source: WL_POINTER_AXIS_SOURCE_WHEEL,
                orientation: if horiz {
                    WL_POINTER_AXIS_HORIZONTAL_SCROLL
                } else {
                    WL_POINTER_AXIS_VERTICAL_SCROLL
                },
                relative_direction: WL_POINTER_AXIS_RELATIVE_DIRECTION_IDENTICAL,
                delta: (f64::from(discrete) / f64::from(step)) * 15.0,
                delta_discrete: discrete,
            };
            wl_signal_emit_mutable(&raw mut inp.pointer.events.axis, (&raw mut axis).cast());
            inp.pointer_dirty = true;
        }
    }
}

fn handle_abs_event(inp: &mut AslInput, ev: &input_event) {
    match u32::from(ev.code) {
        ABS_X => {
            inp.abs_x = f64::from(ev.value) / ABS_MAX_VALUE;
            inp.abs_x_seen = true;
        }
        ABS_Y => {
            inp.abs_y = f64::from(ev.value) / ABS_MAX_VALUE;
            inp.abs_y_seen = true;
        }
        ABS_MT_SLOT => {
            if ev.value >= 0 && (ev.value as usize) < MAX_TOUCH_SLOTS {
                inp.current_slot = ev.value as usize;
            }
        }
        ABS_MT_TRACKING_ID => {
            let s = &mut inp.slots[inp.current_slot];
            if ev.value >= 0 {
                s.tracking_id = ev.value;
                s.active = true;
                s.dirty_down = true;
            } else if ev.value == -2 {
                if s.active {
                    s.active = false;
                    s.dirty_cancel = true;
                }
            } else if s.active {
                s.active = false;
                s.dirty_up = true;
            }
        }
        ABS_MT_POSITION_X => {
            let s = &mut inp.slots[inp.current_slot];
            s.x = f64::from(ev.value) / ABS_MAX_VALUE;
            if s.active && !s.dirty_down {
                s.dirty_motion = true;
            }
        }
        ABS_MT_POSITION_Y => {
            let s = &mut inp.slots[inp.current_slot];
            s.y = f64::from(ev.value) / ABS_MAX_VALUE;
            if s.active && !s.dirty_down {
                s.dirty_motion = true;
            }
        }
        _ => {}
    }
}

unsafe fn flush_syn_report(inp: &mut AslInput, time_msec: u32) {
    // SAFETY: `inp.pointer` and `inp.touch` are initialized wlroots devices.
    unsafe {
        if inp.abs_x_seen || inp.abs_y_seen {
            let mut abs_ev = wlr_pointer_motion_absolute_event {
                pointer: &raw mut inp.pointer,
                time_msec,
                x: inp.abs_x,
                y: inp.abs_y,
            };
            wl_signal_emit_mutable(
                &raw mut inp.pointer.events.motion_absolute,
                (&raw mut abs_ev).cast(),
            );
            inp.abs_x_seen = false;
            inp.abs_y_seen = false;
            inp.pointer_dirty = true;
        }
        if inp.pointer_dirty {
            let ptr_dev = &raw mut inp.pointer;
            wl_signal_emit_mutable(&raw mut (*ptr_dev).events.frame, ptr_dev.cast());
            inp.pointer_dirty = false;
        }

        let mut touch_dirty = false;
        let touch_ptr = &raw mut inp.touch;
        for (i, s) in inp.slots.iter_mut().enumerate() {
            let touch_id = i as i32;
            if s.dirty_down {
                let mut ev = wlr_touch_down_event {
                    touch: touch_ptr,
                    time_msec,
                    touch_id,
                    x: s.x,
                    y: s.y,
                };
                wl_signal_emit_mutable(&raw mut (*touch_ptr).events.down, (&raw mut ev).cast());
                s.dirty_down = false;
                s.dirty_motion = false;
                touch_dirty = true;
            } else if s.dirty_motion {
                let mut ev = wlr_touch_motion_event {
                    touch: touch_ptr,
                    time_msec,
                    touch_id,
                    x: s.x,
                    y: s.y,
                };
                wl_signal_emit_mutable(&raw mut (*touch_ptr).events.motion, (&raw mut ev).cast());
                s.dirty_motion = false;
                touch_dirty = true;
            }
            if s.dirty_up {
                let mut ev = wlr_touch_up_event {
                    touch: touch_ptr,
                    time_msec,
                    touch_id,
                };
                wl_signal_emit_mutable(&raw mut (*touch_ptr).events.up, (&raw mut ev).cast());
                s.dirty_up = false;
                touch_dirty = true;
            }
            if s.dirty_cancel {
                let mut ev = wlr_touch_cancel_event {
                    touch: touch_ptr,
                    time_msec,
                    touch_id,
                };
                wl_signal_emit_mutable(&raw mut (*touch_ptr).events.cancel, (&raw mut ev).cast());
                s.dirty_cancel = false;
                touch_dirty = true;
            }
        }
        if touch_dirty {
            wl_signal_emit_mutable(&raw mut (*touch_ptr).events.frame, ptr::null_mut());
        }
    }
}

unsafe extern "C" fn on_input_readable(_fd: c_int, mask: u32, data: *mut c_void) -> c_int {
    // SAFETY: `data` is the pinned `AslInput` registered with `wl_event_loop_add_fd`.
    unsafe {
        let inp = &mut *data.cast::<AslInput>();
        if (mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR)) != 0 {
            if !inp.fd_source.is_null() {
                wl_event_source_remove(inp.fd_source);
                inp.fd_source = ptr::null_mut();
            }
            close_if_valid(inp.fd);
            inp.fd = -1;
            return 0;
        }

        let mut batch: [input_event; INPUT_BATCH_CAPACITY] = mem::zeroed();
        loop {
            let n = libc::recv(
                inp.fd,
                batch.as_mut_ptr().cast(),
                mem::size_of_val(&batch),
                libc::MSG_DONTWAIT,
            );
            if n <= 0 {
                break;
            }
            let count = (n as usize) / mem::size_of::<input_event>();
            for ev in &batch[..count] {
                let msec = event_time_msec(ev);
                match u32::from(ev.type_) {
                    EV_KEY => handle_key_event(inp, ev, msec),
                    EV_REL => handle_rel_event(inp, ev, msec),
                    EV_ABS => handle_abs_event(inp, ev),
                    EV_SYN if u32::from(ev.code) == SYN_REPORT => flush_syn_report(inp, msec),
                    _ => {}
                }
            }
        }
    }
    0
}

fn connect_input_socket() -> RawFd {
    let path = format!("{}/input", sock_dir());
    // SAFETY: zero-initialized `sockaddr_un`.
    let mut addr: libc::sockaddr_un = unsafe { mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = path.as_bytes();
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() {
        return -1;
    }
    // SAFETY: copying `bytes` into `sun_path` leaving the trailing NUL intact.
    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            addr.sun_path.as_mut_ptr().cast::<u8>(),
            bytes.len(),
        );
    }

    // SAFETY: nonblocking SEQPACKET Unix socket creation and connect.
    let fd = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if fd < 0 {
        return -1;
    }
    // SAFETY: `addr` is valid for `AF_UNIX`.
    let rc = unsafe {
        libc::connect(
            fd,
            (&raw const addr).cast::<libc::sockaddr>(),
            mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if rc < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EINPROGRESS) {
        close_if_valid(fd);
        return -1;
    }
    fd
}
