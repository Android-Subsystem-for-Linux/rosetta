#include "rosetta_wlr.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define ROSETTA_HEADLESS_FRAME_MS 250

struct frame_buffers {
    struct wlr_buffer **bufs;
    size_t len;
};

struct rosetta_output {
    struct wlr_output wlr_output;
    struct rosetta_control *ctrl;
    struct wl_event_loop *loop;
    struct wl_event_source *headless_timer;
    struct wl_listener commit_listener;
    struct wlr_output_mode initial_mode;
    bool visible;
    bool in_flight;
    uint64_t next_frame_seq;
    uint64_t inflight_seq;
    uint32_t inflight_commit_seq;
    struct frame_buffers inflight_bufs;
    struct frame_buffers displayed_bufs;
};

static void release_frame_buffers(struct frame_buffers *fb) {
    for (size_t i = 0; i < fb->len; i++) {
        wlr_buffer_unlock(fb->bufs[i]);
    }
    free(fb->bufs);
    fb->bufs = NULL;
    fb->len = 0;
}

static void wait_buffers_fences(struct wlr_buffer **bufs, size_t len) {
    for (size_t i = 0; i < len; i++) {
        struct rosetta_gfxstream_buffer *gfx = rosetta_gfxstream_buffer_from_wlr(bufs[i]);
        if (gfx) {
            rosetta_gfxstream_buffer_wait_fence(gfx);
        }
    }
}

static int handle_headless_timer(void *data) {
    struct rosetta_output *out = data;
    if (!out->visible && out->wlr_output.enabled) {
        wlr_output_send_frame(&out->wlr_output);
    }
    return 0;
}

static void handle_output_commit_reset_age(struct wl_listener *listener, void *data) {
    struct rosetta_output *out = wl_container_of(listener, out, commit_listener);
    struct wlr_swapchain *sc = out->wlr_output.swapchain;
    if (!sc) {
        return;
    }
    /*
     * Host CompositorGl re-composes the full frame into its target ColorBuffer on every
     * PresentScene. Zeroing swapchain buffer ages guarantees wlr_scene emits the complete
     * visible layer stack rather than a partial-damage sliver.
     */
    for (int i = 0; i < WLR_SWAPCHAIN_CAP; i++) {
        sc->slots[i].age = 0;
    }
}

static bool rosetta_output_test(struct wlr_output *wlr_output,
                                const struct wlr_output_state *state) {
    const uint32_t unsupported =
        WLR_OUTPUT_STATE_GAMMA_LUT | WLR_OUTPUT_STATE_ADAPTIVE_SYNC_ENABLED;
    if (state->committed & unsupported) {
        return false;
    }
    if ((state->committed & WLR_OUTPUT_STATE_BUFFER) && state->buffer) {
        if (rosetta_swapchain_buffer_from_wlr(state->buffer)) {
            return true;
        }
        struct rosetta_gfxstream_buffer *gfx = rosetta_gfxstream_buffer_from_wlr(state->buffer);
        if (gfx && gfx->base.width == wlr_output->width && gfx->base.height == wlr_output->height) {
            return true;
        }
        /* Force non-fullscreen / wl_shm buffers through wlr_scene render pass. */
        return false;
    }
    return true;
}

static bool commit_scene_buffer(struct rosetta_output *out, struct wlr_buffer *buffer) {
    struct rosetta_layer direct_layer = {0};
    const struct rosetta_layer *layers = NULL;
    size_t layers_len = 0;
    struct frame_buffers next_bufs = {0};

    struct rosetta_swapchain_buffer *sc_buf = rosetta_swapchain_buffer_from_wlr(buffer);
    if (sc_buf) {
        layers = sc_buf->layers;
        layers_len = sc_buf->layers_len;
        if (sc_buf->retained_len > 0) {
            next_bufs.bufs = sc_buf->retained;
            next_bufs.len = sc_buf->retained_len;
            sc_buf->retained = NULL;
            sc_buf->retained_len = 0;
            sc_buf->retained_cap = 0;
        }
    } else {
        struct rosetta_gfxstream_buffer *gfx = rosetta_gfxstream_buffer_from_wlr(buffer);
        if (!gfx) {
            return false;
        }
        direct_layer.cb_handle = gfx->cb_handle;
        direct_layer.compose_mode = ROSETTA__DISPLAY__COMPOSE_MODE__COMPOSE_MODE_DEVICE;
        direct_layer.dst_left = 0;
        direct_layer.dst_top = 0;
        direct_layer.dst_right = out->wlr_output.width;
        direct_layer.dst_bottom = out->wlr_output.height;
        direct_layer.src_left = 0.0f;
        direct_layer.src_top = 0.0f;
        direct_layer.src_right = (float)gfx->base.width;
        direct_layer.src_bottom = (float)gfx->base.height;
        direct_layer.blend_mode = ROSETTA__DISPLAY__BLEND_MODE__BLEND_MODE_NONE;
        direct_layer.alpha = 1.0f;
        direct_layer.transform = ROSETTA_TRANSFORM_NONE;
        direct_layer.direct_scanout = true;
        layers = &direct_layer;
        layers_len = 1;

        next_bufs.bufs = malloc(sizeof(struct wlr_buffer *));
        if (next_bufs.bufs) {
            next_bufs.bufs[0] = wlr_buffer_lock(&gfx->base);
            next_bufs.len = 1;
        }
    }

    wait_buffers_fences(next_bufs.bufs, next_bufs.len);

    if (!out->visible) {
        release_frame_buffers(&out->displayed_bufs);
        release_frame_buffers(&out->inflight_bufs);
        out->displayed_bufs = next_bufs;

        struct wlr_output_event_present present = {
            .commit_seq = out->wlr_output.commit_seq + 1,
            .presented = false,
        };
        wlr_output_send_present(&out->wlr_output, &present);
        wl_event_source_timer_update(out->headless_timer, ROSETTA_HEADLESS_FRAME_MS);
        return true;
    }

    const uint64_t seq = ++out->next_frame_seq;
    if (!rosetta_control_present_scene(out->ctrl, seq, layers, layers_len)) {
        release_frame_buffers(&next_bufs);
        return false;
    }

    release_frame_buffers(&out->inflight_bufs);
    out->inflight_bufs = next_bufs;
    out->inflight_seq = seq;
    out->inflight_commit_seq = out->wlr_output.commit_seq + 1;
    out->in_flight = true;
    return true;
}

static bool rosetta_output_commit(struct wlr_output *wlr_output,
                                  const struct wlr_output_state *state) {
    struct rosetta_output *out = wl_container_of(wlr_output, out, wlr_output);
    if (!rosetta_output_test(wlr_output, state)) {
        return false;
    }
    if ((state->committed & WLR_OUTPUT_STATE_BUFFER) && state->buffer) {
        return commit_scene_buffer(out, state->buffer);
    }
    return true;
}

static void rosetta_output_impl_destroy(struct wlr_output *wlr_output) {
    struct rosetta_output *out = wl_container_of(wlr_output, out, wlr_output);
    wl_list_remove(&out->commit_listener.link);
    if (out->headless_timer) {
        wl_event_source_remove(out->headless_timer);
    }
    release_frame_buffers(&out->inflight_bufs);
    release_frame_buffers(&out->displayed_bufs);
    free(out);
}

static const struct wlr_output_impl rosetta_wlr_output_impl = {
    .test = rosetta_output_test,
    .commit = rosetta_output_commit,
    .destroy = rosetta_output_impl_destroy,
};

struct rosetta_output *rosetta_output_create(struct rosetta_backend *backend,
                                             struct wl_display *display,
                                             struct rosetta_control *ctrl,
                                             const struct rosetta_host_info *info) {
    struct rosetta_output *out = calloc(1, sizeof(*out));
    if (!out) {
        return NULL;
    }
    out->ctrl = ctrl;
    out->loop = wl_display_get_event_loop(display);
    out->visible = false;

    struct wlr_output_state state;
    wlr_output_state_init(&state);
    wlr_output_state_set_enabled(&state, true);
    wlr_output_state_set_custom_mode(&state, (int32_t)info->width, (int32_t)info->height,
                                     (int32_t)info->refresh_mhz);
    wlr_output_state_set_scale(&state, info->scale > 0.0f ? info->scale : 1.0f);

    wlr_output_init(&out->wlr_output, (struct wlr_backend *)backend, &rosetta_wlr_output_impl,
                    display, &state);
    wlr_output_state_finish(&state);

    out->initial_mode.width = (int32_t)info->width;
    out->initial_mode.height = (int32_t)info->height;
    out->initial_mode.refresh = (int32_t)info->refresh_mhz;
    out->initial_mode.preferred = true;
    wl_list_insert(&out->wlr_output.modes, &out->initial_mode.link);
    out->wlr_output.current_mode = &out->initial_mode;

    wlr_output_set_name(&out->wlr_output, "ROSETTA-1");
    wlr_output_set_description(&out->wlr_output, "Rosetta Android Display");
    out->wlr_output.make = strdup("Rosetta");
    out->wlr_output.model = strdup("Android Display");

    out->commit_listener.notify = handle_output_commit_reset_age;
    wl_signal_add(&out->wlr_output.events.commit, &out->commit_listener);

    out->headless_timer = wl_event_loop_add_timer(out->loop, handle_headless_timer, out);
    return out;
}

void rosetta_output_destroy(struct rosetta_output *output) {
    if (output) {
        wlr_output_destroy(&output->wlr_output);
    }
}

struct wlr_output *rosetta_output_wlr(struct rosetta_output *output) {
    return &output->wlr_output;
}

void rosetta_output_on_frame_done(void *data, uint64_t frame_seq, uint64_t vsync_time_ns) {
    struct rosetta_output *out = data;
    if (!out) {
        return;
    }

    /*
     * Host has finished posting frame_seq; release the previous displayed frame's locked
     * buffers so 3D clients receive wl_buffer.release on their retired swapchain slot.
     */
    release_frame_buffers(&out->displayed_bufs);
    if (out->in_flight && frame_seq >= out->inflight_seq) {
        out->displayed_bufs = out->inflight_bufs;
        out->inflight_bufs.bufs = NULL;
        out->inflight_bufs.len = 0;
        out->in_flight = false;

        struct timespec when = {
            .tv_sec = (time_t)(vsync_time_ns / 1000000000ULL),
            .tv_nsec = (long)(vsync_time_ns % 1000000000ULL),
        };
        int refresh_ns = out->wlr_output.refresh > 0
                             ? (int)(1000000000000LL / (long long)out->wlr_output.refresh)
                             : 16666667;
        struct wlr_output_event_present present = {
            .commit_seq = out->inflight_commit_seq,
            .presented = true,
            .when = &when,
            .seq = (unsigned)frame_seq,
            .refresh = refresh_ns,
            .flags = WLR_OUTPUT_PRESENT_VSYNC | WLR_OUTPUT_PRESENT_HW_CLOCK |
                     WLR_OUTPUT_PRESENT_HW_COMPLETION | WLR_OUTPUT_PRESENT_ZERO_COPY,
        };
        wlr_output_send_present(&out->wlr_output, &present);
    }

    if (out->visible && out->wlr_output.enabled) {
        wlr_output_send_frame(&out->wlr_output);
    }
}

void rosetta_output_on_configure(void *data, uint32_t width, uint32_t height, uint32_t refresh_mhz,
                                 float scale) {
    struct rosetta_output *out = data;
    if (!out || width == 0 || height == 0) {
        return;
    }
    struct wlr_output_state state;
    wlr_output_state_init(&state);
    wlr_output_state_set_custom_mode(&state, (int32_t)width, (int32_t)height,
                                     (int32_t)(refresh_mhz ? refresh_mhz : 60000));
    if (scale > 0.0f) {
        wlr_output_state_set_scale(&state, scale);
    }
    wlr_output_send_request_state(&out->wlr_output, &state);
    wlr_output_state_finish(&state);
}

void rosetta_output_on_visibility(void *data, bool visible) {
    struct rosetta_output *out = data;
    if (!out) {
        return;
    }
    const bool became_visible = visible && !out->visible;
    out->visible = visible;
    if (visible) {
        wl_event_source_timer_update(out->headless_timer, 0);
        if (became_visible && out->wlr_output.enabled) {
            wlr_output_update_needs_frame(&out->wlr_output);
            wlr_output_send_frame(&out->wlr_output);
        }
    }
}
