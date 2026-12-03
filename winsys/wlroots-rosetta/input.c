#include "rosetta_wlr.h"

#include <errno.h>
#include <linux/input-event-codes.h>
#include <linux/input.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <time.h>
#include <unistd.h>
#include <xkbcommon/xkbcommon.h>

#define MAX_TOUCH_SLOTS 10
#define ABS_MAX_VALUE 65535.0
#define INPUT_BATCH_CAPACITY 64

struct touch_slot {
    int32_t tracking_id;
    bool active;
    bool dirty_down;
    bool dirty_up;
    bool dirty_motion;
    bool dirty_cancel;
    double x;
    double y;
};

struct rosetta_input {
    int fd;
    struct wlr_backend *backend;
    struct wl_event_source *fd_source;
    struct wlr_pointer pointer;
    struct wlr_keyboard keyboard;
    struct wlr_touch touch;
    bool pointer_dirty;
    bool abs_x_seen;
    bool abs_y_seen;
    double abs_x;
    double abs_y;
    int32_t current_slot;
    struct touch_slot slots[MAX_TOUCH_SLOTS];
};

static const struct wlr_pointer_impl rosetta_pointer_impl = {
    .name = "rosetta-pointer",
};

static const struct wlr_keyboard_impl rosetta_keyboard_impl = {
    .name = "rosetta-keyboard",
};

static const struct wlr_touch_impl rosetta_touch_impl = {
    .name = "rosetta-touch",
};

static uint32_t event_time_msec(const struct input_event *ev) {
    if (ev->input_event_sec != 0 || ev->input_event_usec != 0) {
        return (uint32_t)((uint64_t)ev->input_event_sec * 1000ULL +
                          (uint64_t)ev->input_event_usec / 1000ULL);
    }
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint32_t)((uint64_t)ts.tv_sec * 1000ULL + (uint64_t)ts.tv_nsec / 1000000ULL);
}

static void handle_key_event(struct rosetta_input *in, const struct input_event *ev,
                             uint32_t time_msec) {
    if (ev->code >= BTN_LEFT && ev->code <= BTN_TASK) {
        struct wlr_pointer_button_event btn = {
            .pointer = &in->pointer,
            .time_msec = time_msec,
            .button = ev->code,
            .state = ev->value ? WLR_BUTTON_PRESSED : WLR_BUTTON_RELEASED,
        };
        wl_signal_emit_mutable(&in->pointer.events.button, &btn);
        in->pointer_dirty = true;
        return;
    }
    struct wlr_keyboard_key_event key = {
        .time_msec = time_msec,
        .keycode = ev->code,
        .update_state = true,
        .state = ev->value ? WL_KEYBOARD_KEY_STATE_PRESSED : WL_KEYBOARD_KEY_STATE_RELEASED,
    };
    wlr_keyboard_notify_key(&in->keyboard, &key);
}

static void handle_rel_event(struct rosetta_input *in, const struct input_event *ev,
                             uint32_t time_msec) {
    if (ev->code == REL_X || ev->code == REL_Y) {
        double dx = (ev->code == REL_X) ? (double)ev->value : 0.0;
        double dy = (ev->code == REL_Y) ? (double)ev->value : 0.0;
        struct wlr_pointer_motion_event motion = {
            .pointer = &in->pointer,
            .time_msec = time_msec,
            .delta_x = dx,
            .delta_y = dy,
            .unaccel_dx = dx,
            .unaccel_dy = dy,
        };
        wl_signal_emit_mutable(&in->pointer.events.motion, &motion);
        in->pointer_dirty = true;
        return;
    }

    if (ev->code == REL_WHEEL || ev->code == REL_HWHEEL || ev->code == REL_WHEEL_HI_RES ||
        ev->code == REL_HWHEEL_HI_RES) {
        bool horiz = (ev->code == REL_HWHEEL || ev->code == REL_HWHEEL_HI_RES);
        bool hires = (ev->code == REL_WHEEL_HI_RES || ev->code == REL_HWHEEL_HI_RES);
        int32_t discrete = hires ? ev->value : ev->value * WLR_POINTER_AXIS_DISCRETE_STEP;
        /* Linux positive REL_WHEEL scrolls up; Wayland positive vertical axis scrolls down. */
        if (!horiz) {
            discrete = -discrete;
        }
        struct wlr_pointer_axis_event axis = {
            .pointer = &in->pointer,
            .time_msec = time_msec,
            .source = WLR_AXIS_SOURCE_WHEEL,
            .orientation = horiz ? WLR_AXIS_ORIENTATION_HORIZONTAL : WLR_AXIS_ORIENTATION_VERTICAL,
            .delta = ((double)discrete / (double)WLR_POINTER_AXIS_DISCRETE_STEP) * 15.0,
            .delta_discrete = discrete,
        };
        wl_signal_emit_mutable(&in->pointer.events.axis, &axis);
        in->pointer_dirty = true;
    }
}

static void handle_abs_event(struct rosetta_input *in, const struct input_event *ev) {
    switch (ev->code) {
    case ABS_X:
        in->abs_x = (double)ev->value / ABS_MAX_VALUE;
        in->abs_x_seen = true;
        break;
    case ABS_Y:
        in->abs_y = (double)ev->value / ABS_MAX_VALUE;
        in->abs_y_seen = true;
        break;
    case ABS_MT_SLOT:
        if (ev->value >= 0 && ev->value < MAX_TOUCH_SLOTS) {
            in->current_slot = ev->value;
        }
        break;
    case ABS_MT_TRACKING_ID: {
        struct touch_slot *s = &in->slots[in->current_slot];
        if (ev->value >= 0) {
            s->tracking_id = ev->value;
            s->active = true;
            s->dirty_down = true;
        } else if (ev->value == -2) {
            if (s->active) {
                s->active = false;
                s->dirty_cancel = true;
            }
        } else {
            if (s->active) {
                s->active = false;
                s->dirty_up = true;
            }
        }
        break;
    }
    case ABS_MT_POSITION_X: {
        struct touch_slot *s = &in->slots[in->current_slot];
        s->x = (double)ev->value / ABS_MAX_VALUE;
        if (s->active && !s->dirty_down) {
            s->dirty_motion = true;
        }
        break;
    }
    case ABS_MT_POSITION_Y: {
        struct touch_slot *s = &in->slots[in->current_slot];
        s->y = (double)ev->value / ABS_MAX_VALUE;
        if (s->active && !s->dirty_down) {
            s->dirty_motion = true;
        }
        break;
    }
    default:
        break;
    }
}

static void flush_syn_report(struct rosetta_input *in, uint32_t time_msec) {
    if (in->abs_x_seen || in->abs_y_seen) {
        struct wlr_pointer_motion_absolute_event abs_ev = {
            .pointer = &in->pointer,
            .time_msec = time_msec,
            .x = in->abs_x,
            .y = in->abs_y,
        };
        wl_signal_emit_mutable(&in->pointer.events.motion_absolute, &abs_ev);
        in->abs_x_seen = false;
        in->abs_y_seen = false;
        in->pointer_dirty = true;
    }
    if (in->pointer_dirty) {
        wl_signal_emit_mutable(&in->pointer.events.frame, &in->pointer);
        in->pointer_dirty = false;
    }

    bool touch_dirty = false;
    for (int i = 0; i < MAX_TOUCH_SLOTS; i++) {
        struct touch_slot *s = &in->slots[i];
        if (s->dirty_down) {
            struct wlr_touch_down_event ev = {
                .touch = &in->touch,
                .time_msec = time_msec,
                .touch_id = i,
                .x = s->x,
                .y = s->y,
            };
            wl_signal_emit_mutable(&in->touch.events.down, &ev);
            s->dirty_down = false;
            s->dirty_motion = false;
            touch_dirty = true;
        } else if (s->dirty_motion) {
            struct wlr_touch_motion_event ev = {
                .touch = &in->touch,
                .time_msec = time_msec,
                .touch_id = i,
                .x = s->x,
                .y = s->y,
            };
            wl_signal_emit_mutable(&in->touch.events.motion, &ev);
            s->dirty_motion = false;
            touch_dirty = true;
        }
        if (s->dirty_up) {
            struct wlr_touch_up_event ev = {
                .touch = &in->touch,
                .time_msec = time_msec,
                .touch_id = i,
            };
            wl_signal_emit_mutable(&in->touch.events.up, &ev);
            s->dirty_up = false;
            touch_dirty = true;
        }
        if (s->dirty_cancel) {
            struct wlr_touch_cancel_event ev = {
                .touch = &in->touch,
                .time_msec = time_msec,
                .touch_id = i,
            };
            wl_signal_emit_mutable(&in->touch.events.cancel, &ev);
            s->dirty_cancel = false;
            touch_dirty = true;
        }
    }
    if (touch_dirty) {
        wl_signal_emit_mutable(&in->touch.events.frame, NULL);
    }
}

static int on_input_readable(int fd, uint32_t mask, void *data) {
    struct rosetta_input *in = data;
    if (mask & (WL_EVENT_HANGUP | WL_EVENT_ERROR)) {
        if (in->fd_source) {
            wl_event_source_remove(in->fd_source);
            in->fd_source = NULL;
        }
        close(in->fd);
        in->fd = -1;
        return 0;
    }

    struct input_event batch[INPUT_BATCH_CAPACITY];
    for (;;) {
        ssize_t n = recv(in->fd, batch, sizeof(batch), MSG_DONTWAIT);
        if (n <= 0) {
            break;
        }
        size_t count = (size_t)n / sizeof(struct input_event);
        for (size_t i = 0; i < count; i++) {
            const struct input_event *ev = &batch[i];
            const uint32_t msec = event_time_msec(ev);
            switch (ev->type) {
            case EV_KEY:
                handle_key_event(in, ev, msec);
                break;
            case EV_REL:
                handle_rel_event(in, ev, msec);
                break;
            case EV_ABS:
                handle_abs_event(in, ev);
                break;
            case EV_SYN:
                if (ev->code == SYN_REPORT) {
                    flush_syn_report(in, msec);
                }
                break;
            default:
                break;
            }
        }
    }
    return 0;
}

static int connect_input_socket(void) {
    char path[sizeof(((struct sockaddr_un *)0)->sun_path)];
    int n = snprintf(path, sizeof(path), "%s/input", rosetta_sock_dir());
    if (n <= 0 || (size_t)n >= sizeof(path)) {
        return -1;
    }
    int fd = socket(AF_UNIX, SOCK_SEQPACKET | SOCK_CLOEXEC | SOCK_NONBLOCK, 0);
    if (fd < 0) {
        return -1;
    }
    struct sockaddr_un addr = {0};
    addr.sun_family = AF_UNIX;
    strcpy(addr.sun_path, path);
    if (connect(fd, (struct sockaddr *)&addr, sizeof(addr)) < 0 && errno != EINPROGRESS) {
        close(fd);
        return -1;
    }
    return fd;
}

struct rosetta_input *rosetta_input_create(struct wl_event_loop *loop,
                                           struct wlr_backend *backend) {
    struct rosetta_input *in = calloc(1, sizeof(*in));
    if (!in) {
        return NULL;
    }
    in->backend = backend;
    in->fd = connect_input_socket();
    for (int i = 0; i < MAX_TOUCH_SLOTS; i++) {
        in->slots[i].tracking_id = -1;
    }

    wlr_pointer_init(&in->pointer, &rosetta_pointer_impl, "rosetta-pointer");
    wlr_keyboard_init(&in->keyboard, &rosetta_keyboard_impl, "rosetta-keyboard");
    wlr_touch_init(&in->touch, &rosetta_touch_impl, "rosetta-touch");

    struct xkb_context *xkb_ctx = xkb_context_new(XKB_CONTEXT_NO_FLAGS);
    if (xkb_ctx) {
        struct xkb_keymap *keymap = xkb_keymap_new_from_names(xkb_ctx, NULL,
                                                              XKB_KEYMAP_COMPILE_NO_FLAGS);
        if (keymap) {
            wlr_keyboard_set_keymap(&in->keyboard, keymap);
            xkb_keymap_unref(keymap);
        }
        xkb_context_unref(xkb_ctx);
    }

    if (in->fd >= 0) {
        in->fd_source = wl_event_loop_add_fd(loop, in->fd, WL_EVENT_READABLE, on_input_readable,
                                             in);
    }
    return in;
}

void rosetta_input_emit_devices(struct rosetta_input *input) {
    if (!input) {
        return;
    }
    wl_signal_emit_mutable(&input->backend->events.new_input, &input->pointer.base);
    wl_signal_emit_mutable(&input->backend->events.new_input, &input->keyboard.base);
    wl_signal_emit_mutable(&input->backend->events.new_input, &input->touch.base);
}

void rosetta_input_destroy(struct rosetta_input *input) {
    if (!input) {
        return;
    }
    if (input->fd_source) {
        wl_event_source_remove(input->fd_source);
    }
    if (input->fd >= 0) {
        close(input->fd);
    }
    wlr_touch_finish(&input->touch);
    wlr_keyboard_finish(&input->keyboard);
    wlr_pointer_finish(&input->pointer);
    free(input);
}
