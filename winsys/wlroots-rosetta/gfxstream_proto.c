#include "rosetta_wlr.h"

#include <errno.h>
#include <poll.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include "rosetta-gfxstream-unstable-v1-protocol.h"

static const struct wlr_buffer_impl gfxstream_buffer_impl;

static void gfxstream_buffer_destroy(struct wlr_buffer *wlr_buf) {
    struct rosetta_gfxstream_buffer *buf = wl_container_of(wlr_buf, buf, base);
    wl_list_remove(&buf->release.link);
    if (buf->acquire_fence_fd >= 0) {
        close(buf->acquire_fence_fd);
        buf->acquire_fence_fd = -1;
    }
    free(buf);
}

static const struct wlr_buffer_impl gfxstream_buffer_impl = {
    .destroy = gfxstream_buffer_destroy,
};

struct rosetta_gfxstream_buffer *rosetta_gfxstream_buffer_from_wlr(struct wlr_buffer *buffer) {
    if (!buffer || buffer->impl != &gfxstream_buffer_impl) {
        return NULL;
    }
    struct rosetta_gfxstream_buffer *buf = wl_container_of(buffer, buf, base);
    return buf;
}

void rosetta_gfxstream_buffer_wait_fence(struct rosetta_gfxstream_buffer *buf) {
    if (!buf || buf->acquire_fence_fd < 0) {
        return;
    }
    int fd = buf->acquire_fence_fd;
    buf->acquire_fence_fd = -1;
    struct pollfd pfd = {
        .fd = fd,
        .events = POLLIN,
    };
    int rc;
    do {
        rc = poll(&pfd, 1, 100);
    } while (rc < 0 && errno == EINTR);
    if (rc > 0 && (pfd.revents & POLLIN)) {
        uint64_t val = 0;
        (void)read(fd, &val, sizeof(val));
    }
    close(fd);
}

static void handle_buffer_release(struct wl_listener *listener, void *data) {
    struct rosetta_gfxstream_buffer *buf = wl_container_of(listener, buf, release);
    if (buf->resource) {
        wl_buffer_send_release(buf->resource);
    }
}

static void wl_buffer_handle_destroy(struct wl_client *client, struct wl_resource *resource) {
    wl_resource_destroy(resource);
}

static const struct wl_buffer_interface wl_buffer_impl = {
    .destroy = wl_buffer_handle_destroy,
};

static void wl_buffer_handle_resource_destroy(struct wl_resource *resource) {
    struct rosetta_gfxstream_buffer *buf = wl_resource_get_user_data(resource);
    if (!buf) {
        return;
    }
    buf->resource = NULL;
    wlr_buffer_drop(&buf->base);
}

static bool gfxstream_resource_is_instance(struct wl_resource *resource) {
    return wl_resource_instance_of(resource, &wl_buffer_interface, &wl_buffer_impl);
}

static struct wlr_buffer *gfxstream_resource_from_resource(struct wl_resource *resource) {
    struct rosetta_gfxstream_buffer *buf = wl_resource_get_user_data(resource);
    return buf ? &buf->base : NULL;
}

static const struct wlr_buffer_resource_interface gfxstream_resource_iface = {
    .name = "rosetta_gfxstream_buffer",
    .is_instance = gfxstream_resource_is_instance,
    .from_resource = gfxstream_resource_from_resource,
};

static void handle_proto_destroy(struct wl_client *client, struct wl_resource *resource) {
    wl_resource_destroy(resource);
}

static void handle_proto_create_buffer(struct wl_client *client, struct wl_resource *resource,
                                       uint32_t id, uint32_t color_buffer_id, int32_t width,
                                       int32_t height, uint32_t format) {
    if (color_buffer_id == 0 || width <= 0 || height <= 0) {
        wl_resource_post_error(resource, WL_DISPLAY_ERROR_INVALID_OBJECT,
                               "invalid gfxstream buffer %u (%dx%d)", color_buffer_id, width,
                               height);
        return;
    }
    struct rosetta_gfxstream_buffer *buf = calloc(1, sizeof(*buf));
    if (!buf) {
        wl_client_post_no_memory(client);
        return;
    }
    wlr_buffer_init(&buf->base, &gfxstream_buffer_impl, width, height);
    buf->cb_handle = color_buffer_id;
    buf->drm_format = format;
    buf->acquire_fence_fd = -1;
    buf->release.notify = handle_buffer_release;
    wl_signal_add(&buf->base.events.release, &buf->release);

    buf->resource = wl_resource_create(client, &wl_buffer_interface, 1, id);
    if (!buf->resource) {
        wlr_buffer_drop(&buf->base);
        wl_client_post_no_memory(client);
        return;
    }
    wl_resource_set_implementation(buf->resource, &wl_buffer_impl, buf,
                                   wl_buffer_handle_resource_destroy);
}

static void handle_proto_set_acquire_fence(struct wl_client *client, struct wl_resource *resource,
                                           struct wl_resource *buffer_resource, int32_t fence_fd) {
    if (!gfxstream_resource_is_instance(buffer_resource)) {
        close(fence_fd);
        wl_resource_post_error(resource, WL_DISPLAY_ERROR_INVALID_OBJECT,
                               "buffer is not a zwp_rosetta_gfxstream_v1 buffer");
        return;
    }
    struct rosetta_gfxstream_buffer *buf = wl_resource_get_user_data(buffer_resource);
    if (!buf) {
        close(fence_fd);
        return;
    }
    if (buf->acquire_fence_fd >= 0) {
        close(buf->acquire_fence_fd);
    }
    buf->acquire_fence_fd = fence_fd;
}

static const struct zwp_rosetta_gfxstream_v1_interface gfxstream_proto_impl = {
    .destroy = handle_proto_destroy,
    .create_buffer = handle_proto_create_buffer,
    .set_acquire_fence = handle_proto_set_acquire_fence,
};

static void bind_gfxstream_global(struct wl_client *client, void *data, uint32_t version,
                                  uint32_t id) {
    struct wl_resource *res =
        wl_resource_create(client, &zwp_rosetta_gfxstream_v1_interface, (int)version, id);
    if (!res) {
        wl_client_post_no_memory(client);
        return;
    }
    wl_resource_set_implementation(res, &gfxstream_proto_impl, NULL, NULL);
}

struct gfxstream_global_state {
    struct wl_global *global;
    struct wl_listener display_destroy;
};

static void handle_display_destroy(struct wl_listener *listener, void *data) {
    struct gfxstream_global_state *state = wl_container_of(listener, state, display_destroy);
    wl_list_remove(&state->display_destroy.link);
    wl_global_destroy(state->global);
    free(state);
}

bool rosetta_gfxstream_global_create(struct wl_display *display) {
    static bool resource_iface_registered = false;
    if (!resource_iface_registered) {
        wlr_buffer_register_resource_interface(&gfxstream_resource_iface);
        resource_iface_registered = true;
    }

    struct gfxstream_global_state *state = calloc(1, sizeof(*state));
    if (!state) {
        return false;
    }
    state->global = wl_global_create(display, &zwp_rosetta_gfxstream_v1_interface, 1, NULL,
                                     bind_gfxstream_global);
    if (!state->global) {
        free(state);
        return false;
    }
    state->display_destroy.notify = handle_display_destroy;
    wl_display_add_destroy_listener(display, &state->display_destroy);
    return true;
}
