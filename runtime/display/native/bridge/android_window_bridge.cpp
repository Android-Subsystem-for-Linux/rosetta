#include "android_window_bridge.h"

#include <android/hardware_buffer.h>

#include <cstdint>
#include <optional>

#include "gfxstream/host/external_object_manager.h"

namespace gfxstream {
namespace host {

// Forward declaration matching the exact non-virtual exported methods in libgfxstream_backend.so.
// Any ABI drift in 3rdparty/gfxstream fails immediately at link time in lld.
class FrameBuffer {
 public:
  static FrameBuffer* getFB();
  int openColorBuffer(uint32_t p_colorbuffer);
  void closeColorBuffer(uint32_t p_colorbuffer);
  std::optional<BlobDescriptorInfo> exportColorBuffer(uint32_t colorBufferHandle);
  void getDeviceInfo(const char** vendor, const char** renderer, const char** version) const;
};

}  // namespace host
}  // namespace gfxstream

#define ROSETTA_EXPORT __attribute__((visibility("default")))

extern "C" {

ROSETTA_EXPORT int32_t rosetta_gfxstream_open_color_buffer(uint32_t cb_handle) {
  if (cb_handle == 0) {
    return -1;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return -1;
  }
  return fb->openColorBuffer(cb_handle) == 0 ? 0 : -1;
}

ROSETTA_EXPORT void rosetta_gfxstream_close_color_buffer(uint32_t cb_handle) {
  if (cb_handle == 0) {
    return;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return;
  }
  fb->closeColorBuffer(cb_handle);
}

ROSETTA_EXPORT void* rosetta_gfxstream_acquire_ahb(uint32_t cb_handle) {
  if (cb_handle == 0) {
    return nullptr;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return nullptr;
  }
  auto exported = fb->exportColorBuffer(cb_handle);
  if (!exported || exported->descriptorInfo.streamHandleType != STREAM_HANDLE_TYPE_PLATFORM_AHB ||
      exported->descriptorInfo.handle == 0) {
    return nullptr;
  }
  auto* ahb =
      reinterpret_cast<AHardwareBuffer*>(static_cast<uintptr_t>(exported->descriptorInfo.handle));
  AHardwareBuffer_acquire(ahb);
  return ahb;
}

ROSETTA_EXPORT int32_t rosetta_gfxstream_get_device_info(const char** vendor, const char** renderer,
                                                         const char** version) {
  if (!vendor || !renderer || !version) {
    return -1;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return -1;
  }
  fb->getDeviceInfo(vendor, renderer, version);
  return 0;
}

}  // extern "C"
