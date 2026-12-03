#ifndef WINSYS_ANDROID_WINDOW_BRIDGE_H
#define WINSYS_ANDROID_WINDOW_BRIDGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ROSETTA_COMPOSE_DEVICE 2u
#define ROSETTA_COMPOSE_SOLID_COLOR 3u

#define ROSETTA_BLEND_NONE 1
#define ROSETTA_BLEND_PREMULTIPLIED 2

#define ROSETTA_TRANSFORM_NONE 0u
#define ROSETTA_TRANSFORM_FLIP_H 1u
#define ROSETTA_TRANSFORM_FLIP_V 2u
#define ROSETTA_TRANSFORM_ROT_180 3u
#define ROSETTA_TRANSFORM_ROT_90 4u
#define ROSETTA_TRANSFORM_FLIP_H_ROT_90 5u
#define ROSETTA_TRANSFORM_FLIP_V_ROT_90 6u
#define ROSETTA_TRANSFORM_ROT_270 7u

/* Caller guarantees the source crop covers the entire uncropped source buffer. */
#define ROSETTA_LAYER_FLAG_DIRECT_SCANOUT (1u << 0)

typedef struct RosettaComposeLayer {
    uint32_t cb_handle;
    uint32_t compose_mode;
    int32_t dst_left;
    int32_t dst_top;
    int32_t dst_right;
    int32_t dst_bottom;
    float src_left;
    float src_top;
    float src_right;
    float src_bottom;
    int32_t blend_mode;
    float alpha;
    uint8_t color_r;
    uint8_t color_g;
    uint8_t color_b;
    uint8_t color_a;
    uint32_t transform;
    uint32_t flags;
} RosettaComposeLayer;

/* Attaches or resizes the Android ANativeWindow used by gfxstream FrameBuffer. */
int32_t rosetta_gfxstream_attach_window(void* native_window, int32_t width, int32_t height);

/*
 * Detaches the current ANativeWindow synchronously while keeping FrameBuffer's
 * sInitialized flag true so background GL RenderThreads never deadlock.
 */
int32_t rosetta_gfxstream_detach_window(void);

/* Returns 1 if the host gfxstream GL/VK backend supports the given DRM fourcc, 0 otherwise. */
int32_t rosetta_gfxstream_is_format_supported(uint32_t drm_fourcc);

/* Allocates a host ColorBuffer for 2D shm upload or offscreen composition target. Returns 0 on error. */
uint32_t rosetta_gfxstream_create_2d_buffer(int32_t width, int32_t height, uint32_t drm_fourcc);

/* Uploads a dirty pixel rectangle (packed rows, top-left origin) into a host ColorBuffer. */
int32_t rosetta_gfxstream_update_2d_buffer(uint32_t cb_handle, int32_t x, int32_t y, int32_t width,
                                           int32_t height, uint32_t drm_fourcc,
                                           const void* pixels);

/* Releases a host ColorBuffer created by rosetta_gfxstream_create_2d_buffer. */
void rosetta_gfxstream_destroy_2d_buffer(uint32_t cb_handle);

/*
 * Presents a scene graph on the attached ANativeWindow.
 * A single opaque fullscreen uncropped device layer bypasses composition and posts directly.
 * All other scenes compose into target_cb via CompositorGl and then post target_cb.
 */
int32_t rosetta_gfxstream_present_scene(uint32_t target_cb, const RosettaComposeLayer* layers,
                                        uint32_t layer_count, int32_t fb_width, int32_t fb_height);

/* Queries the host GPU vendor, renderer, and version strings owned by FrameBuffer. */
int32_t rosetta_gfxstream_get_device_info(const char** vendor, const char** renderer,
                                          const char** version);

#ifdef __cplusplus
}
#endif

#endif /* WINSYS_ANDROID_WINDOW_BRIDGE_H */
