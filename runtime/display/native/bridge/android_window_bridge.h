#ifndef WINSYS_ANDROID_WINDOW_BRIDGE_H
#define WINSYS_ANDROID_WINDOW_BRIDGE_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Increments gfxstream's reference count on an existing ColorBuffer handle. Returns 0 on success.
 */
int32_t asl_gfxstream_open_color_buffer(uint32_t cb_handle);

/* Decrements gfxstream's reference count on an existing ColorBuffer handle. */
void asl_gfxstream_close_color_buffer(uint32_t cb_handle);

/*
 * Acquires one owned AHardwareBuffer* reference for the given ColorBuffer handle.
 * Caller must release the returned pointer with AHardwareBuffer_release().
 * Returns NULL if cb_handle is unknown or not backed by an AHardwareBuffer.
 */
void* asl_gfxstream_acquire_ahb(uint32_t cb_handle);

/* Queries the host GPU vendor, renderer, and version strings owned by FrameBuffer. */
int32_t asl_gfxstream_get_device_info(const char** vendor, const char** renderer,
                                      const char** version);

/*
 * Injects a pre-opened dlopen handle for libvulkan.so into gfxstream before stream_renderer_init().
 * Passing NULL restores default system loader discovery.
 */
void asl_gfxstream_set_vulkan_loader(void* dlopen_handle);

/*
 * Sets a gfxstream-internal environment override without calling POSIX setenv()/unsetenv().
 * Passing NULL or "" for `value` clears/masks any inherited process environment variable.
 */
void asl_gfxstream_set_env(const char* key, const char* value);

/*
 * Opens an isolated libvulkan.so instance redirected to a custom Android Vulkan HAL driver via
 * libadrenotools. `custom_driver_dir` must end with '/'. On success writes `vkGetInstanceProcAddr`
 * to `*out_get_instance_proc_addr` (if non-NULL) and returns the dlopen handle; returns NULL on
 * failure.
 */
void* asl_adrenotools_open_libvulkan(const char* hook_lib_dir, const char* custom_driver_dir,
                                     const char* custom_driver_name,
                                     void** out_get_instance_proc_addr);

typedef struct AslExternalAhbInfo {
  void* ahb;
  uint32_t width;
  uint32_t height;
  uint32_t drm_fourcc;
  int32_t acquire_fence_fd;
} AslExternalAhbInfo;

typedef int32_t (*AslExternalAhbResolver)(void* opaque, uint32_t cb_handle,
                                          AslExternalAhbInfo* out);

/*
 * Registers a lazy resolver for external AHardwareBuffer handles (such as hardware-decoded video
 * frames in VideoFrameStore) when sampled by guest GLES via EGLImage. Passing NULL clears it.
 */
void asl_gfxstream_set_external_ahb_resolver(AslExternalAhbResolver resolver, void* opaque);

typedef void (*AslExternalAhbReleaseFenceCallback)(void* opaque, uint32_t cb_handle,
                                                   int32_t fence_fd);

/*
 * Registers a callback receiving ownership of a native sync_file release fence FD when gfxstream
 * schedules an asynchronous GPU read of an external AHardwareBuffer. Passing NULL clears it.
 */
void asl_gfxstream_set_external_ahb_release_fence_callback(
    AslExternalAhbReleaseFenceCallback callback, void* opaque);

#ifdef __cplusplus
}
#endif

#endif /* WINSYS_ANDROID_WINDOW_BRIDGE_H */
