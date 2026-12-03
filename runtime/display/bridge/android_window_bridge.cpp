#include "android_window_bridge.h"

#include <android/hardware_buffer.h>
#include <android/native_window.h>

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <vector>

#include "gfxstream/host/gfxstream_format.h"
#include "gfxstream/host/hwc2.h"

namespace gfxstream {
namespace host {

// Forward declaration matching the exact non-virtual exported methods in libgfxstream_backend.so.
// Any ABI drift in 3rdparty/gfxstream fails immediately at link time in lld.
class FrameBuffer {
   public:
    static FrameBuffer* getFB();
    bool setupSubWindow(ANativeWindow* p_window, int wx, int wy, int ww, int wh, int fbw, int fbh,
                        float dpr, float zRot, bool deleteExisting, bool hideWindow);
    bool isFormatSupported(GfxstreamFormat format);
    uint32_t createColorBuffer(int p_width, int p_height, GfxstreamFormat format);
    int openColorBuffer(uint32_t p_colorbuffer);
    bool updateColorBuffer(uint32_t p_colorbuffer, int x, int y, int width, int height,
                           GfxstreamFormat pixelFormat, void* pixels);
    void closeColorBuffer(uint32_t p_colorbuffer);
    bool compose(uint32_t bufferSize, void* buffer, bool post = true);
    bool post(uint32_t p_colorbuffer, bool needLockAndBind = true);
    void getDeviceInfo(const char** vendor, const char** renderer, const char** version) const;
};

}  // namespace host
}  // namespace gfxstream

static_assert(ROSETTA_COMPOSE_DEVICE == gfxstream::host::HWC2_COMPOSITION_DEVICE);
static_assert(ROSETTA_COMPOSE_SOLID_COLOR == gfxstream::host::HWC2_COMPOSITION_SOLID_COLOR);
static_assert(ROSETTA_BLEND_NONE == gfxstream::host::HWC2_BLEND_MODE_NONE);
static_assert(ROSETTA_BLEND_PREMULTIPLIED == gfxstream::host::HWC2_BLEND_MODE_PREMULTIPLIED);
static_assert(ROSETTA_TRANSFORM_NONE == gfxstream::host::HWC_TRANSFORM_NONE);
static_assert(ROSETTA_TRANSFORM_FLIP_H == gfxstream::host::HWC_TRANSFORM_FLIP_H);
static_assert(ROSETTA_TRANSFORM_FLIP_V == gfxstream::host::HWC_TRANSFORM_FLIP_V);
static_assert(ROSETTA_TRANSFORM_ROT_180 == gfxstream::host::HWC_TRANSFORM_ROT_180);
static_assert(ROSETTA_TRANSFORM_ROT_90 == gfxstream::host::HWC_TRANSFORM_ROT_90);
static_assert(ROSETTA_TRANSFORM_FLIP_H_ROT_90 == gfxstream::host::HWC_TRANSFORM_FLIP_H_ROT_90);
static_assert(ROSETTA_TRANSFORM_FLIP_V_ROT_90 == gfxstream::host::HWC_TRANSFORM_FLIP_V_ROT_90);
static_assert(ROSETTA_TRANSFORM_ROT_270 == gfxstream::host::HWC_TRANSFORM_ROT_270);

namespace {

using gfxstream::host::ComposeDevice;
using gfxstream::host::ComposeLayer;
using gfxstream::host::FrameBuffer;
using gfxstream::host::GetGfxstreamFormatFromDrmFormat;
using gfxstream::host::GfxstreamFormat;
using gfxstream::host::HWC2_BLEND_MODE_NONE;
using gfxstream::host::HWC2_BLEND_MODE_PREMULTIPLIED;
using gfxstream::host::HWC2_COMPOSITION_DEVICE;
using gfxstream::host::HWC2_COMPOSITION_SOLID_COLOR;
using gfxstream::host::HWC_TRANSFORM_NONE;
using gfxstream::host::hwc_transform_t;

constexpr uint32_t kMaxComposeLayers = 256;
constexpr uint32_t kStackComposeLayers = 32;

bool isValidTransform(uint32_t transform) {
    return transform <= ROSETTA_TRANSFORM_ROT_270;
}

bool toComposeLayer(const RosettaComposeLayer& src, ComposeLayer* dst) {
    if (src.compose_mode != ROSETTA_COMPOSE_DEVICE &&
        src.compose_mode != ROSETTA_COMPOSE_SOLID_COLOR) {
        return false;
    }
    if (src.blend_mode != ROSETTA_BLEND_NONE && src.blend_mode != ROSETTA_BLEND_PREMULTIPLIED) {
        return false;
    }
    if (!isValidTransform(src.transform)) {
        return false;
    }
    dst->cbHandle = src.cb_handle;
    dst->composeMode = static_cast<gfxstream::host::hwc2_composition_t>(src.compose_mode);
    dst->displayFrame = {src.dst_left, src.dst_top, src.dst_right, src.dst_bottom};
    dst->crop = {src.src_left, src.src_top, src.src_right, src.src_bottom};
    dst->blendMode = src.blend_mode;
    dst->alpha = src.alpha;
    dst->color = {src.color_r, src.color_g, src.color_b, src.color_a};
    dst->transform = static_cast<hwc_transform_t>(src.transform);
    return true;
}

bool canDirectScanout(const RosettaComposeLayer& layer, int32_t fb_width, int32_t fb_height) {
    return (layer.flags & ROSETTA_LAYER_FLAG_DIRECT_SCANOUT) != 0 &&
           layer.compose_mode == ROSETTA_COMPOSE_DEVICE && layer.cb_handle != 0 &&
           layer.dst_left == 0 && layer.dst_top == 0 && layer.dst_right == fb_width &&
           layer.dst_bottom == fb_height && layer.transform == ROSETTA_TRANSFORM_NONE &&
           layer.blend_mode == ROSETTA_BLEND_NONE && layer.alpha >= 1.0f;
}

}  // namespace

#define ROSETTA_EXPORT __attribute__((visibility("default")))

extern "C" {

typedef void (*SubWindowRepaintCallback)(void*);

/*
 * Upstream Bazel selects native_sub_window_stub.cpp on @platforms//os:android.
 * Wrapping these three symbols at link time injects the real Android ANativeWindow
 * implementation into libgfxstream_backend.so while keeping 3rdparty/gfxstream read-only.
 */
ROSETTA_EXPORT void* __wrap_createSubWindow(ANativeWindow* p_window, int /*x*/, int /*y*/,
                                            int width, int height, float dpr,
                                            SubWindowRepaintCallback /*repaint_callback*/,
                                            void* /*repaint_callback_param*/, int hideWindow) {
    if (!p_window || hideWindow) {
        return nullptr;
    }
    const int32_t buf_w = static_cast<int32_t>(width * dpr);
    const int32_t buf_h = static_cast<int32_t>(height * dpr);
    if (buf_w <= 0 || buf_h <= 0) {
        return nullptr;
    }
    ANativeWindow_acquire(p_window);
    if (ANativeWindow_setBuffersGeometry(p_window, buf_w, buf_h,
                                         AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM) != 0) {
        ANativeWindow_release(p_window);
        return nullptr;
    }
    return p_window;
}

ROSETTA_EXPORT void __wrap_destroySubWindow(void* win) {
    if (win) {
        ANativeWindow_release(static_cast<ANativeWindow*>(win));
    }
}

ROSETTA_EXPORT int __wrap_moveSubWindow(ANativeWindow* /*p_parent_window*/, void* p_sub_window,
                                        int /*x*/, int /*y*/, int width, int height, float dpr) {
    if (!p_sub_window) {
        return 0;
    }
    const int32_t buf_w = static_cast<int32_t>(width * dpr);
    const int32_t buf_h = static_cast<int32_t>(height * dpr);
    if (buf_w <= 0 || buf_h <= 0) {
        return 0;
    }
    return ANativeWindow_setBuffersGeometry(static_cast<ANativeWindow*>(p_sub_window), buf_w, buf_h,
                                            AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM) == 0
               ? 1
               : 0;
}

/*
 * Upstream shouldEnableCoreProfile() returns true for SELECTED_RENDERER_HOST with GLES 3+
 * without checking isGles2Gles(). On Android native GLES drivers that sets m_coreProfile=true
 * and compiles "#version 330 core" in GLEScontext::setupImageBlitState(), failing with
 * Invalid #version and breaking 3D fast-blit ColorBuffer presentation.
 */
ROSETTA_EXPORT bool __wrap__ZN9gfxstream4host2gl23shouldEnableCoreProfileEv(void) {
    return false;
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_attach_window(void* native_window, int32_t width,
                                                       int32_t height) {
    if (!native_window || width <= 0 || height <= 0) {
        return -1;
    }
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return -1;
    }
    const bool ok = fb->setupSubWindow(static_cast<ANativeWindow*>(native_window), 0, 0, width,
                                       height, width, height, 1.0f, 0.0f, /*deleteExisting=*/true,
                                       /*hideWindow=*/false);
    return ok ? 0 : -1;
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_detach_window(void) {
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return -1;
    }
    // Use setupSubWindow(..., deleteExisting=true, hideWindow=true) instead of removeSubWindow():
    // removeSubWindow() clears sInitialized=false and permanently deadlocks subsequent background
    // RenderThread::waitUntilInitialized() calls.
    (void)fb->setupSubWindow(nullptr, 0, 0, 0, 0, 0, 0, 1.0f, 0.0f, /*deleteExisting=*/true,
                             /*hideWindow=*/true);
    return 0;
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_is_format_supported(uint32_t drm_fourcc) {
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return 0;
    }
    auto fmt = GetGfxstreamFormatFromDrmFormat(drm_fourcc);
    if (!fmt.has_value()) {
        return 0;
    }
    return fb->isFormatSupported(*fmt) ? 1 : 0;
}

ROSETTA_EXPORT uint32_t rosetta_gfxstream_create_2d_buffer(int32_t width, int32_t height,
                                                           uint32_t drm_fourcc) {
    if (width <= 0 || height <= 0) {
        return 0;
    }
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return 0;
    }
    auto fmt = GetGfxstreamFormatFromDrmFormat(drm_fourcc);
    if (!fmt.has_value()) {
        return 0;
    }
    const uint32_t handle = fb->createColorBuffer(width, height, *fmt);
    if (handle != 0) {
        (void)fb->openColorBuffer(handle);
    }
    return handle;
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_update_2d_buffer(uint32_t cb_handle, int32_t x, int32_t y,
                                                          int32_t width, int32_t height,
                                                          uint32_t drm_fourcc, const void* pixels) {
    if (cb_handle == 0 || x < 0 || y < 0 || width <= 0 || height <= 0 || !pixels) {
        return -1;
    }
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return -1;
    }
    auto fmt = GetGfxstreamFormatFromDrmFormat(drm_fourcc);
    if (!fmt.has_value()) {
        return -1;
    }
    return fb->updateColorBuffer(cb_handle, x, y, width, height, *fmt, const_cast<void*>(pixels))
               ? 0
               : -1;
}

ROSETTA_EXPORT void rosetta_gfxstream_destroy_2d_buffer(uint32_t cb_handle) {
    if (cb_handle == 0) {
        return;
    }
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return;
    }
    fb->closeColorBuffer(cb_handle);
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_present_scene(uint32_t target_cb,
                                                       const RosettaComposeLayer* layers,
                                                       uint32_t layer_count, int32_t fb_width,
                                                       int32_t fb_height) {
    if (fb_width <= 0 || fb_height <= 0 || layer_count > kMaxComposeLayers) {
        return -1;
    }
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return -1;
    }

    if (layer_count == 1) {
        if (!layers) {
            return -1;
        }
        if (canDirectScanout(layers[0], fb_width, fb_height)) {
            return fb->post(layers[0].cb_handle, true) ? 0 : -1;
        }
    }

    if (target_cb == 0) {
        return -1;
    }

    const uint32_t effective_layers = (layer_count == 0) ? 1u : layer_count;
    const size_t total_bytes = sizeof(ComposeDevice) + effective_layers * sizeof(ComposeLayer);

    alignas(ComposeDevice) uint8_t stack_buf[sizeof(ComposeDevice) +
                                             kStackComposeLayers * sizeof(ComposeLayer)];
    std::vector<uint8_t> heap_buf;
    uint8_t* raw = stack_buf;
    if (effective_layers > kStackComposeLayers) {
        heap_buf.resize(total_bytes);
        raw = heap_buf.data();
    }

    auto* dev = reinterpret_cast<ComposeDevice*>(raw);
    dev->version = 1;
    dev->targetHandle = target_cb;
    dev->numLayers = effective_layers;

    if (layer_count == 0) {
        ComposeLayer clear_layer{};
        clear_layer.cbHandle = 0;
        clear_layer.composeMode = HWC2_COMPOSITION_SOLID_COLOR;
        clear_layer.displayFrame = {0, 0, fb_width, fb_height};
        clear_layer.crop = {0.0f, 0.0f, 1.0f, 1.0f};
        clear_layer.blendMode = HWC2_BLEND_MODE_NONE;
        clear_layer.alpha = 1.0f;
        clear_layer.color = {0, 0, 0, 255};
        clear_layer.transform = HWC_TRANSFORM_NONE;
        std::memcpy(&dev->layer[0], &clear_layer, sizeof(ComposeLayer));
    } else {
        if (!layers) {
            return -1;
        }
        for (uint32_t i = 0; i < layer_count; ++i) {
            ComposeLayer dst{};
            if (!toComposeLayer(layers[i], &dst)) {
                return -1;
            }
            std::memcpy(&dev->layer[i], &dst, sizeof(ComposeLayer));
        }
    }

    if (!fb->compose(static_cast<uint32_t>(total_bytes), dev, /*post=*/false)) {
        return -1;
    }
    return fb->post(target_cb, true) ? 0 : -1;
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_get_device_info(const char** vendor, const char** renderer,
                                                         const char** version) {
    if (!vendor || !renderer || !version) {
        return -1;
    }
    FrameBuffer* fb = FrameBuffer::getFB();
    if (!fb) {
        return -1;
    }
    fb->getDeviceInfo(vendor, renderer, version);
    return 0;
}

}  // extern "C"
