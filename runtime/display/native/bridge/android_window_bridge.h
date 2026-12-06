#ifndef WINSYS_ANDROID_WINDOW_BRIDGE_H
#define WINSYS_ANDROID_WINDOW_BRIDGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Increments gfxstream's reference count on an existing ColorBuffer handle. Returns 0 on success.
 */
int32_t rosetta_gfxstream_open_color_buffer(uint32_t cb_handle);

/* Decrements gfxstream's reference count on an existing ColorBuffer handle. */
void rosetta_gfxstream_close_color_buffer(uint32_t cb_handle);

/*
 * Acquires one owned AHardwareBuffer* reference for the given ColorBuffer handle.
 * Caller must release the returned pointer with AHardwareBuffer_release().
 * Returns NULL if cb_handle is unknown or not backed by an AHardwareBuffer.
 */
void* rosetta_gfxstream_acquire_ahb(uint32_t cb_handle);

/* Queries the host GPU vendor, renderer, and version strings owned by FrameBuffer. */
int32_t rosetta_gfxstream_get_device_info(const char** vendor, const char** renderer,
                                          const char** version);

#ifdef __cplusplus
}
#endif

#endif /* WINSYS_ANDROID_WINDOW_BRIDGE_H */
