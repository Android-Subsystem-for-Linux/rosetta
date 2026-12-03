#include "rosetta_wlr.h"

#include <stdlib.h>

static const struct wlr_buffer_impl swapchain_buffer_impl;

void rosetta_swapchain_buffer_clear(struct rosetta_swapchain_buffer *buf) {
    if (!buf) {
        return;
    }
    for (size_t i = 0; i < buf->retained_len; i++) {
        wlr_buffer_unlock(buf->retained[i]);
    }
    buf->retained_len = 0;
    buf->layers_len = 0;
}

static void swapchain_buffer_destroy(struct wlr_buffer *wlr_buf) {
    struct rosetta_swapchain_buffer *buf = wl_container_of(wlr_buf, buf, base);
    rosetta_swapchain_buffer_clear(buf);
    free(buf->layers);
    free(buf->retained);
    free(buf);
}

static bool swapchain_buffer_begin_data_ptr_access(struct wlr_buffer *buffer, uint32_t flags,
                                                   void **data, uint32_t *format, size_t *stride) {
    /* Rosetta output swapchain buffers carry GPU composition layer lists, not CPU pixels. */
    return false;
}

static void swapchain_buffer_end_data_ptr_access(struct wlr_buffer *buffer) {
}

static const struct wlr_buffer_impl swapchain_buffer_impl = {
    .destroy = swapchain_buffer_destroy,
    .begin_data_ptr_access = swapchain_buffer_begin_data_ptr_access,
    .end_data_ptr_access = swapchain_buffer_end_data_ptr_access,
};

struct rosetta_swapchain_buffer *rosetta_swapchain_buffer_from_wlr(struct wlr_buffer *buffer) {
    if (!buffer || buffer->impl != &swapchain_buffer_impl) {
        return NULL;
    }
    struct rosetta_swapchain_buffer *buf = wl_container_of(buffer, buf, base);
    return buf;
}

struct rosetta_allocator {
    struct wlr_allocator base;
};

static struct wlr_buffer *rosetta_alloc_create_buffer(struct wlr_allocator *wlr_alloc, int width,
                                                      int height,
                                                      const struct wlr_drm_format *format) {
    struct rosetta_swapchain_buffer *buf = calloc(1, sizeof(*buf));
    if (!buf) {
        return NULL;
    }
    wlr_buffer_init(&buf->base, &swapchain_buffer_impl, width, height);
    return &buf->base;
}

static void rosetta_alloc_destroy(struct wlr_allocator *wlr_alloc) {
    struct rosetta_allocator *alloc = wl_container_of(wlr_alloc, alloc, base);
    free(alloc);
}

static const struct wlr_allocator_interface rosetta_allocator_impl = {
    .create_buffer = rosetta_alloc_create_buffer,
    .destroy = rosetta_alloc_destroy,
};

struct wlr_allocator *rosetta_allocator_create(void) {
    struct rosetta_allocator *alloc = calloc(1, sizeof(*alloc));
    if (!alloc) {
        return NULL;
    }
    wlr_allocator_init(&alloc->base, &rosetta_allocator_impl, WLR_BUFFER_CAP_DATA_PTR);
    return &alloc->base;
}
