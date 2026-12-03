#include "rosetta_wlr.h"

#include <math.h>
#include <stdlib.h>

struct rosetta_render_pass {
    struct wlr_render_pass base;
    struct rosetta_swapchain_buffer *target;
    struct rosetta_layer *layers;
    size_t layers_len;
    size_t layers_cap;
    struct wlr_buffer **retained;
    size_t retained_len;
    size_t retained_cap;
};

static bool pass_push_layer(struct rosetta_render_pass *pass, const struct rosetta_layer *layer) {
    if (pass->layers_len >= ROSETTA_MAX_COMPOSE_LAYERS) {
        return false;
    }
    if (pass->layers_len == pass->layers_cap) {
        size_t new_cap = pass->layers_cap ? pass->layers_cap * 2 : 16;
        struct rosetta_layer *grown = realloc(pass->layers, new_cap * sizeof(*grown));
        if (!grown) {
            return false;
        }
        pass->layers = grown;
        pass->layers_cap = new_cap;
    }
    pass->layers[pass->layers_len++] = *layer;
    return true;
}

static void pass_retain_buffer(struct rosetta_render_pass *pass, struct wlr_buffer *buf) {
    for (size_t i = 0; i < pass->retained_len; i++) {
        if (pass->retained[i] == buf) {
            return;
        }
    }
    if (pass->retained_len == pass->retained_cap) {
        size_t new_cap = pass->retained_cap ? pass->retained_cap * 2 : 8;
        struct wlr_buffer **grown = realloc(pass->retained, new_cap * sizeof(*grown));
        if (!grown) {
            return;
        }
        pass->retained = grown;
        pass->retained_cap = new_cap;
    }
    pass->retained[pass->retained_len++] = wlr_buffer_lock(buf);
}

static uint8_t float_to_u8(float v) {
    if (v <= 0.0f) {
        return 0;
    }
    if (v >= 1.0f) {
        return 255;
    }
    return (uint8_t)lroundf(v * 255.0f);
}

static void pass_add_rect_box(struct rosetta_render_pass *pass, const struct wlr_box *box,
                              uint32_t rgba, Rosetta__Display__BlendMode blend) {
    if (box->width <= 0 || box->height <= 0) {
        return;
    }
    struct rosetta_layer layer = {
        .cb_handle = 0,
        .compose_mode = ROSETTA__DISPLAY__COMPOSE_MODE__COMPOSE_MODE_SOLID_COLOR,
        .dst_left = box->x,
        .dst_top = box->y,
        .dst_right = box->x + box->width,
        .dst_bottom = box->y + box->height,
        .src_left = 0.0f,
        .src_top = 0.0f,
        .src_right = 1.0f,
        .src_bottom = 1.0f,
        .blend_mode = blend,
        .alpha = 1.0f,
        .color_rgba = rgba,
        .transform = ROSETTA_TRANSFORM_NONE,
        .direct_scanout = false,
    };
    (void)pass_push_layer(pass, &layer);
}

static void rosetta_pass_add_rect(struct wlr_render_pass *wlr_pass,
                                  const struct wlr_render_rect_options *options) {
    struct rosetta_render_pass *pass = wl_container_of(wlr_pass, pass, base);
    struct wlr_box box = {0};
    wlr_render_rect_options_get_box(options, &pass->target->base, &box);
    if (wlr_box_empty(&box)) {
        return;
    }

    const uint32_t rgba = ((uint32_t)float_to_u8(options->color.r) << 24) |
                          ((uint32_t)float_to_u8(options->color.g) << 16) |
                          ((uint32_t)float_to_u8(options->color.b) << 8) |
                          (uint32_t)float_to_u8(options->color.a);
    const Rosetta__Display__BlendMode blend =
        (options->blend_mode == WLR_RENDER_BLEND_MODE_NONE)
            ? ROSETTA__DISPLAY__BLEND_MODE__BLEND_MODE_NONE
            : ROSETTA__DISPLAY__BLEND_MODE__BLEND_MODE_PREMULTIPLIED;

    if (!options->clip) {
        pass_add_rect_box(pass, &box, rgba, blend);
        return;
    }

    int nrects = 0;
    const pixman_box32_t *rects =
        pixman_region32_rectangles((pixman_region32_t *)options->clip, &nrects);
    for (int i = 0; i < nrects; i++) {
        struct wlr_box clip = {
            .x = rects[i].x1,
            .y = rects[i].y1,
            .width = rects[i].x2 - rects[i].x1,
            .height = rects[i].y2 - rects[i].y1,
        };
        struct wlr_box inter = {0};
        if (wlr_box_intersection(&inter, &box, &clip)) {
            pass_add_rect_box(pass, &inter, rgba, blend);
        }
    }
}

static void emit_clipped_texture_layer(struct rosetta_render_pass *pass,
                                       const struct rosetta_texture_info *tex,
                                       const struct wlr_fbox *src_box,
                                       const struct wlr_box *dst_box,
                                       const struct wlr_box *clipped_dst, float alpha,
                                       Rosetta__Display__BlendMode blend,
                                       enum wl_output_transform wl_transform) {
    const double u0 = (double)(clipped_dst->x - dst_box->x) / (double)dst_box->width;
    const double u1 =
        (double)(clipped_dst->x + clipped_dst->width - dst_box->x) / (double)dst_box->width;
    const double v0 = (double)(clipped_dst->y - dst_box->y) / (double)dst_box->height;
    const double v1 =
        (double)(clipped_dst->y + clipped_dst->height - dst_box->y) / (double)dst_box->height;

    const float sl = (float)(src_box->x + u0 * src_box->width);
    const float sr = (float)(src_box->x + u1 * src_box->width);
    const float st = (float)(src_box->y + v0 * src_box->height);
    const float sb = (float)(src_box->y + v1 * src_box->height);

    const bool full_crop = sl <= 0.001f && st <= 0.001f &&
                           sr >= (float)tex->width - 0.001f &&
                           sb >= (float)tex->height - 0.001f;

    struct rosetta_layer layer = {
        .cb_handle = tex->cb_handle,
        .compose_mode = ROSETTA__DISPLAY__COMPOSE_MODE__COMPOSE_MODE_DEVICE,
        .dst_left = clipped_dst->x,
        .dst_top = clipped_dst->y,
        .dst_right = clipped_dst->x + clipped_dst->width,
        .dst_bottom = clipped_dst->y + clipped_dst->height,
        .src_left = sl,
        .src_top = st,
        .src_right = sr,
        .src_bottom = sb,
        .blend_mode = blend,
        .alpha = alpha,
        .color_rgba = 0,
        .transform = rosetta_wl_transform_to_hwc(wl_transform),
        .direct_scanout = full_crop,
    };
    (void)pass_push_layer(pass, &layer);
}

static void rosetta_pass_add_texture(struct wlr_render_pass *wlr_pass,
                                     const struct wlr_render_texture_options *options) {
    struct rosetta_render_pass *pass = wl_container_of(wlr_pass, pass, base);
    struct rosetta_texture_info tex = {0};
    if (!rosetta_texture_inspect(options->texture, &tex) || tex.cb_handle == 0) {
        return;
    }

    struct wlr_fbox src_box = {0};
    struct wlr_box dst_box = {0};
    wlr_render_texture_options_get_src_box(options, &src_box);
    wlr_render_texture_options_get_dst_box(options, &dst_box);
    if (wlr_box_empty(&dst_box) || wlr_fbox_empty(&src_box)) {
        return;
    }

    if (tex.gfx_buf) {
        pass_retain_buffer(pass, &tex.gfx_buf->base);
    }

    const float alpha = wlr_render_texture_options_get_alpha(options);
    const Rosetta__Display__BlendMode blend =
        (options->blend_mode == WLR_RENDER_BLEND_MODE_NONE)
            ? ROSETTA__DISPLAY__BLEND_MODE__BLEND_MODE_NONE
            : ROSETTA__DISPLAY__BLEND_MODE__BLEND_MODE_PREMULTIPLIED;

    if (!options->clip) {
        emit_clipped_texture_layer(pass, &tex, &src_box, &dst_box, &dst_box, alpha, blend,
                                   options->transform);
        return;
    }

    int nrects = 0;
    const pixman_box32_t *rects =
        pixman_region32_rectangles((pixman_region32_t *)options->clip, &nrects);
    for (int i = 0; i < nrects; i++) {
        struct wlr_box clip = {
            .x = rects[i].x1,
            .y = rects[i].y1,
            .width = rects[i].x2 - rects[i].x1,
            .height = rects[i].y2 - rects[i].y1,
        };
        struct wlr_box inter = {0};
        if (wlr_box_intersection(&inter, &dst_box, &clip)) {
            emit_clipped_texture_layer(pass, &tex, &src_box, &dst_box, &inter, alpha, blend,
                                       options->transform);
        }
    }
}

static bool rosetta_pass_submit(struct wlr_render_pass *wlr_pass) {
    struct rosetta_render_pass *pass = wl_container_of(wlr_pass, pass, base);
    struct rosetta_swapchain_buffer *target = pass->target;

    rosetta_swapchain_buffer_clear(target);
    free(target->layers);
    free(target->retained);
    target->layers = pass->layers;
    target->layers_len = pass->layers_len;
    target->layers_cap = pass->layers_cap;
    target->retained = pass->retained;
    target->retained_len = pass->retained_len;
    target->retained_cap = pass->retained_cap;

    free(pass);
    return true;
}

static const struct wlr_render_pass_impl rosetta_pass_impl = {
    .submit = rosetta_pass_submit,
    .add_texture = rosetta_pass_add_texture,
    .add_rect = rosetta_pass_add_rect,
};

struct wlr_render_pass *rosetta_render_pass_begin(struct rosetta_swapchain_buffer *target) {
    if (!target) {
        return NULL;
    }
    struct rosetta_render_pass *pass = calloc(1, sizeof(*pass));
    if (!pass) {
        return NULL;
    }
    wlr_render_pass_init(&pass->base, &rosetta_pass_impl);
    pass->target = target;
    return &pass->base;
}
