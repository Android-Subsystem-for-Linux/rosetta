#ifndef ROSETTA_WLR_H
#define ROSETTA_WLR_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include <pixman.h>
#include <wayland-server-core.h>
#include <wayland-server-protocol.h>
#include <wlr/backend.h>
#include <wlr/backend/interface.h>
#include <wlr/interfaces/wlr_buffer.h>
#include <wlr/interfaces/wlr_keyboard.h>
#include <wlr/interfaces/wlr_output.h>
#include <wlr/interfaces/wlr_pointer.h>
#include <wlr/interfaces/wlr_touch.h>
#include <wlr/render/allocator.h>
#include <wlr/render/drm_format_set.h>
#include <wlr/render/interface.h>
#include <wlr/render/pass.h>
#include <wlr/render/swapchain.h>
#include <wlr/render/wlr_renderer.h>
#include <wlr/render/wlr_texture.h>
#include <wlr/types/wlr_buffer.h>
#include <wlr/types/wlr_output.h>
#include <wlr/types/wlr_shm.h>

#include "display.pb-c.h"

#define ROSETTA_PROTOCOL_VERSION 1u
#define ROSETTA_MAX_COMPOSE_LAYERS 256u
#define ROSETTA_DEFAULT_SOCK_DIR "/mnt/asl/display/sock"

#define ROSETTA_TRANSFORM_NONE 0u
#define ROSETTA_TRANSFORM_FLIP_H 1u
#define ROSETTA_TRANSFORM_FLIP_V 2u
#define ROSETTA_TRANSFORM_ROT_180 3u
#define ROSETTA_TRANSFORM_ROT_90 4u
#define ROSETTA_TRANSFORM_FLIP_H_ROT_90 5u
#define ROSETTA_TRANSFORM_FLIP_V_ROT_90 6u
#define ROSETTA_TRANSFORM_ROT_270 7u

struct rosetta_control;
struct rosetta_backend;
struct rosetta_output;
struct rosetta_renderer;
struct rosetta_allocator;
struct rosetta_input;

struct rosetta_layer {
    uint32_t cb_handle;
    Rosetta__Display__ComposeMode compose_mode;
    int32_t dst_left;
    int32_t dst_top;
    int32_t dst_right;
    int32_t dst_bottom;
    float src_left;
    float src_top;
    float src_right;
    float src_bottom;
    Rosetta__Display__BlendMode blend_mode;
    float alpha;
    uint32_t color_rgba;
    uint32_t transform;
    bool direct_scanout;
};

struct rosetta_gfxstream_buffer {
    struct wlr_buffer base;
    struct wl_resource *resource;
    struct wl_listener release;
    uint32_t cb_handle;
    uint32_t drm_format;
    int acquire_fence_fd;
};

struct rosetta_swapchain_buffer {
    struct wlr_buffer base;
    struct rosetta_layer *layers;
    size_t layers_len;
    size_t layers_cap;
    struct wlr_buffer **retained;
    size_t retained_len;
    size_t retained_cap;
};

struct rosetta_host_info {
    uint32_t width;
    uint32_t height;
    uint32_t refresh_mhz;
    float scale;
    bool bgra_supported;
};

struct rosetta_control_callbacks {
    void (*on_frame_done)(void *data, uint64_t frame_seq, uint64_t vsync_time_ns);
    void (*on_configure)(void *data, uint32_t width, uint32_t height, uint32_t refresh_mhz,
                         float scale);
    void (*on_visibility)(void *data, bool visible);
    void (*on_clipboard)(void *data, const char *mime_type, const uint8_t *bytes, size_t len);
    void (*on_ime_commit)(void *data, const Rosetta__Display__ImeCommit *commit);
};

/* Socket path helper */
const char *rosetta_sock_dir(void);

/* control.c */
struct rosetta_control *rosetta_control_connect(struct wl_event_loop *loop,
                                                struct rosetta_host_info *out_info);
void rosetta_control_set_callbacks(struct rosetta_control *ctrl,
                                   const struct rosetta_control_callbacks *cbs, void *data);
void rosetta_control_destroy(struct rosetta_control *ctrl);
bool rosetta_control_shm_create(struct rosetta_control *ctrl, uint32_t buffer_id, uint32_t width,
                                uint32_t height, uint32_t drm_fourcc, uint32_t stride,
                                uint64_t size, uint32_t *out_cb_handle, int *out_fd,
                                uint64_t *out_size);
bool rosetta_control_shm_update(struct rosetta_control *ctrl, uint32_t buffer_id, int32_t x,
                                int32_t y, int32_t width, int32_t height, uint32_t offset,
                                uint32_t stride, uint32_t drm_fourcc);
void rosetta_control_shm_destroy(struct rosetta_control *ctrl, uint32_t buffer_id);
bool rosetta_control_present_scene(struct rosetta_control *ctrl, uint64_t frame_seq,
                                   const struct rosetta_layer *layers, size_t layers_len);
bool rosetta_control_send_clipboard(struct rosetta_control *ctrl, const char *mime_type,
                                    const uint8_t *bytes, size_t len);
bool rosetta_control_send_pointer_lock(struct rosetta_control *ctrl, bool locked);
bool rosetta_control_send_ime_state(struct rosetta_control *ctrl, bool active, int32_t cursor_x,
                                    int32_t cursor_y, int32_t cursor_w, int32_t cursor_h);

/* seat_bridge.c */
struct wlr_seat;
void rosetta_seat_bridge_set_control(struct rosetta_control *ctrl);
void rosetta_seat_bridge_attach(struct wl_display *display, struct wlr_seat *seat);
void rosetta_seat_bridge_on_clipboard(void *data, const char *mime_type, const uint8_t *bytes,
                                      size_t len);
void rosetta_seat_bridge_on_ime_commit(void *data, const Rosetta__Display__ImeCommit *commit);
void rosetta_seat_bridge_on_pointer_lock(bool locked);

/* gfxstream_proto.c */
bool rosetta_gfxstream_global_create(struct wl_display *display);
struct rosetta_gfxstream_buffer *rosetta_gfxstream_buffer_from_wlr(struct wlr_buffer *buffer);
void rosetta_gfxstream_buffer_wait_fence(struct rosetta_gfxstream_buffer *buf);

/* allocator.c */
struct wlr_allocator *rosetta_allocator_create(void);
struct rosetta_swapchain_buffer *rosetta_swapchain_buffer_from_wlr(struct wlr_buffer *buffer);
void rosetta_swapchain_buffer_clear(struct rosetta_swapchain_buffer *buf);

/* renderer.c */
struct rosetta_texture_info {
    uint32_t cb_handle;
    uint32_t width;
    uint32_t height;
    struct rosetta_gfxstream_buffer *gfx_buf;
};

struct wlr_renderer *rosetta_renderer_create(struct rosetta_control *ctrl, bool bgra_supported);
bool rosetta_renderer_is_rosetta(struct wlr_renderer *renderer);
bool rosetta_texture_inspect(struct wlr_texture *texture, struct rosetta_texture_info *out);
uint32_t rosetta_wl_transform_to_hwc(enum wl_output_transform transform);

/* render_pass.c */
struct wlr_render_pass *rosetta_render_pass_begin(struct rosetta_swapchain_buffer *target);

/* output.c */
struct rosetta_output *rosetta_output_create(struct rosetta_backend *backend,
                                             struct wl_display *display,
                                             struct rosetta_control *ctrl,
                                             const struct rosetta_host_info *info);
void rosetta_output_destroy(struct rosetta_output *output);
struct wlr_output *rosetta_output_wlr(struct rosetta_output *output);
void rosetta_output_on_frame_done(void *data, uint64_t frame_seq, uint64_t vsync_time_ns);
void rosetta_output_on_configure(void *data, uint32_t width, uint32_t height, uint32_t refresh_mhz,
                                 float scale);
void rosetta_output_on_visibility(void *data, bool visible);

/* input.c */
struct rosetta_input *rosetta_input_create(struct wl_event_loop *loop, struct wlr_backend *backend);
void rosetta_input_emit_devices(struct rosetta_input *input);
void rosetta_input_destroy(struct rosetta_input *input);

/* backend.c */
struct wlr_backend *rosetta_backend_create(struct wl_display *display);
bool rosetta_backend_is_rosetta(struct wlr_backend *backend);
struct rosetta_control *rosetta_backend_control(struct wlr_backend *backend);
bool rosetta_backend_bgra_supported(struct wlr_backend *backend);

#endif /* ROSETTA_WLR_H */
