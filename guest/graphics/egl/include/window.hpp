#pragma once

#include <memory>
#include <utility>

#include "ANativeWindowEmulated.h"
#include "drm-uapi/drm_fourcc.h"

namespace asl {
using ClientBuffer = void;

// CXX binds methods and smart pointers. These factories construct the two
// upstream classes, including the empty move-only buffer vector.
inline gfxstream::EmulatedANativeWindow* new_window(uint32_t width, uint32_t height,
                                                    uint32_t format) {
  return new gfxstream::EmulatedANativeWindow(width, height, format, {});
}

inline std::unique_ptr<gfxstream::EmulatedAHardwareBuffer> new_buffer(
    uint32_t width, uint32_t height, uint32_t format, std::shared_ptr<VirtGpuResource> resource) {
  return std::make_unique<gfxstream::EmulatedAHardwareBuffer>(width, height, format,
                                                              std::move(resource));
}

inline int export_dmabuf(VirtGpuResource& resource) {
  struct VirtGpuExternalHandle handle = {};
  if (resource.exportBlob(handle) != 0) {
    return -1;
  }
  return static_cast<int>(handle.osHandle);
}

inline std::shared_ptr<VirtGpuResource> import_dmabuf(VirtGpuDevice& device, int fd) {
  struct VirtGpuExternalHandle handle = {};
  handle.osHandle = fd;
  handle.type = kMemHandleDmabuf;
  return device.importBlob(handle);
}

}  // namespace asl

constexpr uint32_t ASL_AHB_RGBA = gfxstream::GFXSTREAM_AHB_FORMAT_R8G8B8A8_UNORM;
constexpr uint32_t ASL_AHB_BGRA = gfxstream::GFXSTREAM_AHB_FORMAT_B8G8R8A8_UNORM;
constexpr uint32_t ASL_AHB_RGBA1010102 = gfxstream::GFXSTREAM_AHB_FORMAT_R10G10B10A2_UNORM;
constexpr uint32_t ASL_AHB_RGBA16F = gfxstream::GFXSTREAM_AHB_FORMAT_R16G16B16A16_FLOAT;
constexpr uint32_t ASL_DRM_RGBA = DRM_FORMAT_ABGR8888;
constexpr uint32_t ASL_DRM_BGRA = DRM_FORMAT_ARGB8888;
constexpr uint32_t ASL_DRM_XRGB = DRM_FORMAT_XRGB8888;
constexpr uint32_t ASL_DRM_XBGR = DRM_FORMAT_XBGR8888;
constexpr uint32_t ASL_DRM_ABGR2101010 = DRM_FORMAT_ABGR2101010;
constexpr uint32_t ASL_DRM_XBGR2101010 = DRM_FORMAT_XBGR2101010;
constexpr uint32_t ASL_DRM_ABGR16161616F = DRM_FORMAT_ABGR16161616F;
constexpr uint32_t ASL_DRM_NV12 = DRM_FORMAT_NV12;
constexpr uint32_t ASL_DRM_P010 = DRM_FORMAT_P010;
constexpr uint32_t ASL_VIRGL_RGBA = VIRGL_FORMAT_R8G8B8A8_UNORM;
constexpr uint32_t ASL_VIRGL_BGRA = VIRGL_FORMAT_B8G8R8A8_UNORM;
