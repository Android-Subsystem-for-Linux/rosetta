#include "rosetta_wlr.h"

#include <stdio.h>
#include <stdlib.h>

struct rosetta_backend {
    struct wlr_backend base;
    struct wl_display *display;
    struct wl_listener display_destroy;
    struct rosetta_control *ctrl;
    struct rosetta_output *output;
    struct rosetta_input *input;
    bool bgra_supported;
    bool started;
};

static const struct wlr_backend_impl rosetta_backend_impl;

static bool rosetta_backend_start(struct wlr_backend *wlr_backend) {
    struct rosetta_backend *b = wl_container_of(wlr_backend, b, base);
    if (b->started) {
        return true;
    }
    b->started = true;
    wl_signal_emit_mutable(&b->base.events.new_output, rosetta_output_wlr(b->output));
    rosetta_input_emit_devices(b->input);
    wlr_output_schedule_frame(rosetta_output_wlr(b->output));
    return true;
}

static void rosetta_backend_destroy(struct wlr_backend *wlr_backend) {
    struct rosetta_backend *b = wl_container_of(wlr_backend, b, base);
    wl_list_remove(&b->display_destroy.link);
    wlr_backend_finish(&b->base);
    rosetta_seat_bridge_set_control(NULL);
    rosetta_input_destroy(b->input);
    rosetta_output_destroy(b->output);
    rosetta_control_destroy(b->ctrl);
    free(b);
}

static uint32_t rosetta_backend_get_buffer_caps(struct wlr_backend *wlr_backend) {
    return WLR_BUFFER_CAP_DATA_PTR;
}

static const struct wlr_backend_impl rosetta_backend_impl = {
    .start = rosetta_backend_start,
    .destroy = rosetta_backend_destroy,
    .get_buffer_caps = rosetta_backend_get_buffer_caps,
};

static void handle_display_destroy(struct wl_listener *listener, void *data) {
    struct rosetta_backend *b = wl_container_of(listener, b, display_destroy);
    wlr_backend_destroy(&b->base);
}

struct wlr_backend *rosetta_backend_create(struct wl_display *display) {
    struct wl_event_loop *loop = wl_display_get_event_loop(display);
    struct rosetta_host_info info = {0};
    struct rosetta_control *ctrl = rosetta_control_connect(loop, &info);
    if (!ctrl) {
        return NULL;
    }

    struct rosetta_backend *b = calloc(1, sizeof(*b));
    if (!b) {
        rosetta_control_destroy(ctrl);
        return NULL;
    }
    wlr_backend_init(&b->base, &rosetta_backend_impl);
    b->display = display;
    b->ctrl = ctrl;
    b->bgra_supported = info.bgra_supported;

    b->output = rosetta_output_create(b, display, ctrl, &info);
    if (!b->output) {
        rosetta_control_destroy(ctrl);
        free(b);
        return NULL;
    }

    rosetta_seat_bridge_set_control(ctrl);
    struct rosetta_control_callbacks cbs = {
        .on_frame_done = rosetta_output_on_frame_done,
        .on_configure = rosetta_output_on_configure,
        .on_visibility = rosetta_output_on_visibility,
        .on_clipboard = rosetta_seat_bridge_on_clipboard,
        .on_ime_commit = rosetta_seat_bridge_on_ime_commit,
    };
    rosetta_control_set_callbacks(ctrl, &cbs, b->output);

    b->input = rosetta_input_create(loop, &b->base);

    b->display_destroy.notify = handle_display_destroy;
    wl_display_add_destroy_listener(display, &b->display_destroy);
    return &b->base;
}

bool rosetta_backend_is_rosetta(struct wlr_backend *backend) {
    return backend && backend->impl == &rosetta_backend_impl;
}

struct rosetta_control *rosetta_backend_control(struct wlr_backend *backend) {
    if (!rosetta_backend_is_rosetta(backend)) {
        return NULL;
    }
    struct rosetta_backend *b = wl_container_of(backend, b, base);
    return b->ctrl;
}

bool rosetta_backend_bgra_supported(struct wlr_backend *backend) {
    if (!rosetta_backend_is_rosetta(backend)) {
        return false;
    }
    struct rosetta_backend *b = wl_container_of(backend, b, base);
    return b->bgra_supported;
}
