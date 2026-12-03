#include "rosetta_wlr.h"

#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <unistd.h>

#define ROSETTA_FOURCC(a, b, c, d) \
    ((uint32_t)(a) | ((uint32_t)(b) << 8) | ((uint32_t)(c) << 16) | ((uint32_t)(d) << 24))

#define ROSETTA_DRM_FORMAT_XRGB8888 ROSETTA_FOURCC('X', 'R', '2', '4')
#define ROSETTA_DRM_FORMAT_ARGB8888 ROSETTA_FOURCC('A', 'R', '2', '4')
#define ROSETTA_DRM_FORMAT_XBGR8888 ROSETTA_FOURCC('X', 'B', '2', '4')
#define ROSETTA_DRM_FORMAT_ABGR8888 ROSETTA_FOURCC('A', 'B', '2', '4')
#define ROSETTA_DRM_MOD_LINEAR 0ULL
#define ROSETTA_DRM_MOD_INVALID ((1ULL << 56) - 1ULL)

#define MAX_INDIVIDUAL_DAMAGE_RECTS 16

static const uint32_t SHM_FORMATS[] = {
    ROSETTA_DRM_FORMAT_ARGB8888,
    ROSETTA_DRM_FORMAT_XRGB8888,
    ROSETTA_DRM_FORMAT_ABGR8888,
    ROSETTA_DRM_FORMAT_XBGR8888,
};

struct rosetta_renderer {
    struct wlr_renderer base;
    struct rosetta_control *ctrl;
    struct wlr_drm_format_set render_formats;
    uint32_t next_shm_id;
    bool bgra_supported;
};

enum rosetta_texture_kind {
    ROSETTA_TEX_SHM = 1,
    ROSETTA_TEX_GFXSTREAM = 2,
};

struct rosetta_texture {
    struct wlr_texture base;
    struct rosetta_renderer *renderer;
    enum rosetta_texture_kind kind;
    uint32_t cb_handle;
    uint32_t drm_format;
    /* ROSETTA_TEX_SHM state */
    uint32_t shm_id;
    int memfd;
    uint8_t *mapped;
    size_t mapped_size;
    uint32_t stride;
    /* ROSETTA_TEX_GFXSTREAM non-owning back-reference (locked per frame in pass) */
    struct rosetta_gfxstream_buffer *gfx_buf;
    struct wl_listener gfx_destroy;
};

static const struct wlr_renderer_impl rosetta_renderer_impl;
static const struct wlr_texture_impl rosetta_texture_impl;

static bool is_supported_shm_format(uint32_t fmt) {
    for (size_t i = 0; i < sizeof(SHM_FORMATS) / sizeof(SHM_FORMATS[0]); i++) {
        if (SHM_FORMATS[i] == fmt) {
            return true;
        }
    }
    return false;
}

uint32_t rosetta_wl_transform_to_hwc(enum wl_output_transform transform) {
    switch (transform) {
    case WL_OUTPUT_TRANSFORM_NORMAL:
        return ROSETTA_TRANSFORM_NONE;
    case WL_OUTPUT_TRANSFORM_90:
        return ROSETTA_TRANSFORM_ROT_270;
    case WL_OUTPUT_TRANSFORM_180:
        return ROSETTA_TRANSFORM_ROT_180;
    case WL_OUTPUT_TRANSFORM_270:
        return ROSETTA_TRANSFORM_ROT_90;
    case WL_OUTPUT_TRANSFORM_FLIPPED:
        return ROSETTA_TRANSFORM_FLIP_H;
    case WL_OUTPUT_TRANSFORM_FLIPPED_90:
        return ROSETTA_TRANSFORM_FLIP_V_ROT_90;
    case WL_OUTPUT_TRANSFORM_FLIPPED_180:
        return ROSETTA_TRANSFORM_FLIP_V;
    case WL_OUTPUT_TRANSFORM_FLIPPED_270:
        return ROSETTA_TRANSFORM_FLIP_H_ROT_90;
    default:
        return ROSETTA_TRANSFORM_NONE;
    }
}

static bool copy_and_upload_shm_rect(struct rosetta_texture *tex, const uint8_t *src,
                                     size_t src_stride, int32_t x, int32_t y, int32_t w,
                                     int32_t h) {
    if (x < 0) {
        w += x;
        x = 0;
    }
    if (y < 0) {
        h += y;
        y = 0;
    }
    if (x + w > (int32_t)tex->base.width) {
        w = (int32_t)tex->base.width - x;
    }
    if (y + h > (int32_t)tex->base.height) {
        h = (int32_t)tex->base.height - y;
    }
    if (w <= 0 || h <= 0) {
        return true;
    }

    const size_t row_bytes = (size_t)w * 4u;
    const size_t x_bytes = (size_t)x * 4u;
    if (x == 0 && (uint32_t)w == tex->base.width && src_stride == tex->stride) {
        const size_t offset = (size_t)y * tex->stride;
        memcpy(tex->mapped + offset, src + offset, (size_t)h * tex->stride);
    } else {
        for (int32_t row = 0; row < h; row++) {
            const size_t src_off = (size_t)(y + row) * src_stride + x_bytes;
            const size_t dst_off = (size_t)(y + row) * tex->stride + x_bytes;
            memcpy(tex->mapped + dst_off, src + src_off, row_bytes);
        }
    }

    return rosetta_control_shm_update(tex->renderer->ctrl, tex->shm_id, x, y, w, h, 0,
                                      tex->stride, tex->drm_format);
}

static bool rosetta_texture_update_from_buffer(struct wlr_texture *wlr_tex,
                                               struct wlr_buffer *buffer,
                                               const pixman_region32_t *damage) {
    struct rosetta_texture *tex = wl_container_of(wlr_tex, tex, base);
    if (tex->kind != ROSETTA_TEX_SHM) {
        return false;
    }
    if ((uint32_t)buffer->width != tex->base.width ||
        (uint32_t)buffer->height != tex->base.height) {
        return false;
    }

    void *data = NULL;
    uint32_t format = 0;
    size_t stride = 0;
    if (!wlr_buffer_begin_data_ptr_access(buffer, WLR_BUFFER_DATA_PTR_ACCESS_READ, &data, &format,
                                          &stride)) {
        return false;
    }
    if (format != tex->drm_format || !data) {
        wlr_buffer_end_data_ptr_access(buffer);
        return false;
    }

    bool ok = true;
    if (!damage) {
        ok = copy_and_upload_shm_rect(tex, data, stride, 0, 0, buffer->width, buffer->height);
    } else {
        int nrects = 0;
        const pixman_box32_t *rects = pixman_region32_rectangles((pixman_region32_t *)damage,
                                                                 &nrects);
        if (nrects > MAX_INDIVIDUAL_DAMAGE_RECTS) {
            const pixman_box32_t *ext = pixman_region32_extents((pixman_region32_t *)damage);
            ok = copy_and_upload_shm_rect(tex, data, stride, ext->x1, ext->y1, ext->x2 - ext->x1,
                                          ext->y2 - ext->y1);
        } else {
            for (int i = 0; i < nrects && ok; i++) {
                ok = copy_and_upload_shm_rect(tex, data, stride, rects[i].x1, rects[i].y1,
                                              rects[i].x2 - rects[i].x1,
                                              rects[i].y2 - rects[i].y1);
            }
        }
    }

    wlr_buffer_end_data_ptr_access(buffer);
    return ok;
}

static void rosetta_texture_destroy(struct wlr_texture *wlr_tex) {
    struct rosetta_texture *tex = wl_container_of(wlr_tex, tex, base);
    if (tex->kind == ROSETTA_TEX_SHM) {
        if (tex->mapped && tex->mapped != MAP_FAILED) {
            munmap(tex->mapped, tex->mapped_size);
        }
        if (tex->memfd >= 0) {
            close(tex->memfd);
        }
        if (tex->shm_id != 0) {
            rosetta_control_shm_destroy(tex->renderer->ctrl, tex->shm_id);
        }
    } else if (tex->kind == ROSETTA_TEX_GFXSTREAM && tex->gfx_buf) {
        wl_list_remove(&tex->gfx_destroy.link);
        tex->gfx_buf = NULL;
    }
    free(tex);
}

static const struct wlr_texture_impl rosetta_texture_impl = {
    .update_from_buffer = rosetta_texture_update_from_buffer,
    .destroy = rosetta_texture_destroy,
};

bool rosetta_texture_inspect(struct wlr_texture *texture, struct rosetta_texture_info *out) {
    if (!texture || texture->impl != &rosetta_texture_impl || !out) {
        return false;
    }
    struct rosetta_texture *tex = wl_container_of(texture, tex, base);
    out->cb_handle = tex->cb_handle;
    out->width = tex->base.width;
    out->height = tex->base.height;
    out->gfx_buf = (tex->kind == ROSETTA_TEX_GFXSTREAM) ? tex->gfx_buf : NULL;
    return true;
}

static void handle_gfx_buf_destroy(struct wl_listener *listener, void *data) {
    struct rosetta_texture *tex = wl_container_of(listener, tex, gfx_destroy);
    wl_list_remove(&tex->gfx_destroy.link);
    tex->gfx_buf = NULL;
}

static struct wlr_texture *create_gfxstream_texture(struct rosetta_renderer *r,
                                                    struct rosetta_gfxstream_buffer *gfx) {
    struct rosetta_texture *tex = calloc(1, sizeof(*tex));
    if (!tex) {
        return NULL;
    }
    wlr_texture_init(&tex->base, &r->base, &rosetta_texture_impl, (uint32_t)gfx->base.width,
                     (uint32_t)gfx->base.height);
    tex->renderer = r;
    tex->kind = ROSETTA_TEX_GFXSTREAM;
    tex->cb_handle = gfx->cb_handle;
    tex->drm_format = gfx->drm_format;
    tex->memfd = -1;
    tex->gfx_buf = gfx;
    tex->gfx_destroy.notify = handle_gfx_buf_destroy;
    wl_signal_add(&gfx->base.events.destroy, &tex->gfx_destroy);
    return &tex->base;
}

static struct wlr_texture *create_shm_texture(struct rosetta_renderer *r,
                                              struct wlr_buffer *buffer) {
    void *data = NULL;
    uint32_t format = 0;
    size_t src_stride = 0;
    if (!wlr_buffer_begin_data_ptr_access(buffer, WLR_BUFFER_DATA_PTR_ACCESS_READ, &data, &format,
                                          &src_stride)) {
        return NULL;
    }
    if (!data || !is_supported_shm_format(format) || buffer->width <= 0 || buffer->height <= 0) {
        wlr_buffer_end_data_ptr_access(buffer);
        return NULL;
    }

    const uint32_t width = (uint32_t)buffer->width;
    const uint32_t height = (uint32_t)buffer->height;
    const uint32_t dst_stride = width * 4u;
    const uint64_t req_size = (uint64_t)dst_stride * (uint64_t)height;
    const uint32_t shm_id = ++r->next_shm_id;

    uint32_t cb_handle = 0;
    int memfd = -1;
    uint64_t mapped_size = 0;
    if (!rosetta_control_shm_create(r->ctrl, shm_id, width, height, format, dst_stride, req_size,
                                    &cb_handle, &memfd, &mapped_size)) {
        wlr_buffer_end_data_ptr_access(buffer);
        return NULL;
    }

    uint8_t *mapped = mmap(NULL, (size_t)mapped_size, PROT_READ | PROT_WRITE, MAP_SHARED, memfd, 0);
    if (mapped == MAP_FAILED) {
        close(memfd);
        rosetta_control_shm_destroy(r->ctrl, shm_id);
        wlr_buffer_end_data_ptr_access(buffer);
        return NULL;
    }

    struct rosetta_texture *tex = calloc(1, sizeof(*tex));
    if (!tex) {
        munmap(mapped, (size_t)mapped_size);
        close(memfd);
        rosetta_control_shm_destroy(r->ctrl, shm_id);
        wlr_buffer_end_data_ptr_access(buffer);
        return NULL;
    }
    wlr_texture_init(&tex->base, &r->base, &rosetta_texture_impl, width, height);
    tex->renderer = r;
    tex->kind = ROSETTA_TEX_SHM;
    tex->cb_handle = cb_handle;
    tex->drm_format = format;
    tex->shm_id = shm_id;
    tex->memfd = memfd;
    tex->mapped = mapped;
    tex->mapped_size = (size_t)mapped_size;
    tex->stride = dst_stride;

    bool ok = copy_and_upload_shm_rect(tex, data, src_stride, 0, 0, buffer->width, buffer->height);
    wlr_buffer_end_data_ptr_access(buffer);
    if (!ok) {
        wlr_texture_destroy(&tex->base);
        return NULL;
    }
    return &tex->base;
}

static struct wlr_texture *rosetta_texture_from_buffer(struct wlr_renderer *wlr_r,
                                                       struct wlr_buffer *buffer) {
    struct rosetta_renderer *r = wl_container_of(wlr_r, r, base);
    struct rosetta_gfxstream_buffer *gfx = rosetta_gfxstream_buffer_from_wlr(buffer);
    if (gfx) {
        return create_gfxstream_texture(r, gfx);
    }
    return create_shm_texture(r, buffer);
}

static struct wlr_render_pass *rosetta_begin_buffer_pass(
    struct wlr_renderer *wlr_r, struct wlr_buffer *buffer,
    const struct wlr_buffer_pass_options *options) {
    return rosetta_render_pass_begin(rosetta_swapchain_buffer_from_wlr(buffer));
}

static const uint32_t *rosetta_get_shm_texture_formats(struct wlr_renderer *wlr_r, size_t *len) {
    *len = sizeof(SHM_FORMATS) / sizeof(SHM_FORMATS[0]);
    return SHM_FORMATS;
}

static const struct wlr_drm_format_set *rosetta_get_render_formats(struct wlr_renderer *wlr_r) {
    struct rosetta_renderer *r = wl_container_of(wlr_r, r, base);
    return &r->render_formats;
}

static uint32_t rosetta_get_render_buffer_caps(struct wlr_renderer *wlr_r) {
    return WLR_BUFFER_CAP_DATA_PTR;
}

static void rosetta_renderer_destroy(struct wlr_renderer *wlr_r) {
    struct rosetta_renderer *r = wl_container_of(wlr_r, r, base);
    wlr_drm_format_set_finish(&r->render_formats);
    free(r);
}

static const struct wlr_renderer_impl rosetta_renderer_impl = {
    .get_shm_texture_formats = rosetta_get_shm_texture_formats,
    .get_render_formats = rosetta_get_render_formats,
    .get_render_buffer_caps = rosetta_get_render_buffer_caps,
    .texture_from_buffer = rosetta_texture_from_buffer,
    .begin_buffer_pass = rosetta_begin_buffer_pass,
    .destroy = rosetta_renderer_destroy,
};

struct wlr_renderer *rosetta_renderer_create(struct rosetta_control *ctrl, bool bgra_supported) {
    struct rosetta_renderer *r = calloc(1, sizeof(*r));
    if (!r) {
        return NULL;
    }
    wlr_renderer_init(&r->base, &rosetta_renderer_impl);
    r->ctrl = ctrl;
    r->bgra_supported = bgra_supported;
    wlr_drm_format_set_add(&r->render_formats, ROSETTA_DRM_FORMAT_ARGB8888,
                           ROSETTA_DRM_MOD_INVALID);
    wlr_drm_format_set_add(&r->render_formats, ROSETTA_DRM_FORMAT_ARGB8888, ROSETTA_DRM_MOD_LINEAR);
    wlr_drm_format_set_add(&r->render_formats, ROSETTA_DRM_FORMAT_XRGB8888,
                           ROSETTA_DRM_MOD_INVALID);
    wlr_drm_format_set_add(&r->render_formats, ROSETTA_DRM_FORMAT_XRGB8888, ROSETTA_DRM_MOD_LINEAR);
    return &r->base;
}

bool rosetta_renderer_is_rosetta(struct wlr_renderer *renderer) {
    return renderer && renderer->impl == &rosetta_renderer_impl;
}
