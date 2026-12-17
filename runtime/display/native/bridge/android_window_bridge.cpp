#include "android_window_bridge.h"

#include <adrenotools/driver.h>
#include <adrenotools/priv.h>
#include <android/hardware_buffer.h>
#include <dlfcn.h>
#include <unistd.h>

#include <cstdint>
#include <mutex>
#include <optional>
#include <string>

#include "gfxstream/host/external_object_manager.h"

namespace gfxstream {
namespace base {
__attribute__((visibility("default"))) void setEnvironmentVariable(const std::string& key,
                                                                   const std::string& value);
}  // namespace base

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

namespace vk {
void setVulkanLibraryHandle(void* handle);
}  // namespace vk

}  // namespace host
}  // namespace gfxstream

#define ASL_EXPORT __attribute__((visibility("default")))

extern "C" {

ASL_EXPORT int32_t asl_gfxstream_open_color_buffer(uint32_t cb_handle) {
  if (cb_handle == 0) {
    return -1;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return -1;
  }
  return fb->openColorBuffer(cb_handle) == 0 ? 0 : -1;
}

ASL_EXPORT void asl_gfxstream_close_color_buffer(uint32_t cb_handle) {
  if (cb_handle == 0) {
    return;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return;
  }
  fb->closeColorBuffer(cb_handle);
}

ASL_EXPORT void* asl_gfxstream_acquire_ahb(uint32_t cb_handle) {
  if (cb_handle == 0) {
    return nullptr;
  }
  auto* fb = gfxstream::host::FrameBuffer::getFB();
  if (!fb) {
    return nullptr;
  }
  if (fb->openColorBuffer(cb_handle) != 0) {
    return nullptr;
  }
  struct ColorBufferRefGuard {
    gfxstream::host::FrameBuffer* fb;
    uint32_t handle;
    ~ColorBufferRefGuard() {
      fb->closeColorBuffer(handle);
    }
  } guard{fb, cb_handle};
  auto exported = fb->exportColorBuffer(cb_handle);
  if (!exported || exported->descriptorInfo.streamHandleType != STREAM_HANDLE_TYPE_PLATFORM_AHB) {
    return nullptr;
  }
  const auto* rawHandle =
      std::get_if<gfxstream::host::ExternalHandleType>(&exported->descriptorInfo.descriptor);
  if (!rawHandle || *rawHandle == 0) {
    return nullptr;
  }
  auto* ahb = reinterpret_cast<AHardwareBuffer*>(static_cast<uintptr_t>(*rawHandle));
  AHardwareBuffer_acquire(ahb);
  return ahb;
}

ASL_EXPORT int32_t asl_gfxstream_get_device_info(const char** vendor, const char** renderer,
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

ASL_EXPORT void asl_gfxstream_set_vulkan_loader(void* dlopen_handle) {
  gfxstream::host::vk::setVulkanLibraryHandle(dlopen_handle);
}

ASL_EXPORT void asl_gfxstream_set_env(const char* key, const char* value) {
  if (!key || key[0] == '\0') {
    return;
  }
  gfxstream::base::setEnvironmentVariable(key, value ? value : "");
}

namespace {
std::mutex gExternalAhbMutex;
AslExternalAhbResolver gExternalAhbResolver = nullptr;
void* gExternalAhbOpaque = nullptr;
AslExternalAhbReleaseFenceCallback gExternalAhbReleaseFenceCallback = nullptr;
void* gExternalAhbReleaseFenceOpaque = nullptr;

bool dispatchExternalAhbResolver(void* /*opaque*/, uint32_t handle,
                                 gfxstream::host::ExternalAhbInfo* out) {
  std::lock_guard<std::mutex> lock(gExternalAhbMutex);
  auto resolver = gExternalAhbResolver;
  if (!resolver || !out) {
    return false;
  }
  AslExternalAhbInfo info = {nullptr, 0, 0, 0, -1};
  if (!resolver(gExternalAhbOpaque, handle, &info) || !info.ahb) {
    return false;
  }
  out->ahb = info.ahb;
  out->width = info.width;
  out->height = info.height;
  out->drmFourcc = info.drm_fourcc;
  out->acquireFenceFd = info.acquire_fence_fd;
  return true;
}

void dispatchExternalAhbReleaseFence(void* /*opaque*/, uint32_t handle, int fenceFd) {
  std::lock_guard<std::mutex> lock(gExternalAhbMutex);
  auto callback = gExternalAhbReleaseFenceCallback;
  if (callback) {
    callback(gExternalAhbReleaseFenceOpaque, handle, static_cast<int32_t>(fenceFd));
  } else if (fenceFd >= 0) {
    close(fenceFd);
  }
}
}  // namespace

ASL_EXPORT void asl_gfxstream_set_external_ahb_resolver(AslExternalAhbResolver resolver,
                                                        void* opaque) {
  if (resolver) {
    {
      std::lock_guard<std::mutex> lock(gExternalAhbMutex);
      gExternalAhbResolver = resolver;
      gExternalAhbOpaque = opaque;
    }
    gfxstream::host::ExternalObjectManager::get()->setExternalAhbResolver(
        &dispatchExternalAhbResolver, nullptr);
  } else {
    gfxstream::host::ExternalObjectManager::get()->setExternalAhbResolver(nullptr, nullptr);
    std::lock_guard<std::mutex> lock(gExternalAhbMutex);
    gExternalAhbResolver = nullptr;
    gExternalAhbOpaque = nullptr;
  }
}

ASL_EXPORT void asl_gfxstream_set_external_ahb_release_fence_callback(
    AslExternalAhbReleaseFenceCallback callback, void* opaque) {
  if (callback) {
    {
      std::lock_guard<std::mutex> lock(gExternalAhbMutex);
      gExternalAhbReleaseFenceCallback = callback;
      gExternalAhbReleaseFenceOpaque = opaque;
    }
    gfxstream::host::ExternalObjectManager::get()->setExternalAhbReleaseFenceCallback(
        &dispatchExternalAhbReleaseFence, nullptr);
  } else {
    gfxstream::host::ExternalObjectManager::get()->setExternalAhbReleaseFenceCallback(nullptr,
                                                                                      nullptr);
    std::lock_guard<std::mutex> lock(gExternalAhbMutex);
    gExternalAhbReleaseFenceCallback = nullptr;
    gExternalAhbReleaseFenceOpaque = nullptr;
  }
}

ASL_EXPORT void* asl_adrenotools_open_libvulkan(const char* hook_lib_dir,
                                                const char* custom_driver_dir,
                                                const char* custom_driver_name,
                                                void** out_get_instance_proc_addr) {
  if (!hook_lib_dir || !custom_driver_dir || !custom_driver_name) {
    return nullptr;
  }
  using OpenLibVulkanFn = decltype(&adrenotools_open_libvulkan);
  static OpenLibVulkanFn sOpenLibVulkan = []() -> OpenLibVulkanFn {
    void* lib = dlopen("libadrenotools.so", RTLD_NOW | RTLD_LOCAL);
    if (!lib) {
      return nullptr;
    }
    return reinterpret_cast<OpenLibVulkanFn>(dlsym(lib, "adrenotools_open_libvulkan"));
  }();
  if (!sOpenLibVulkan) {
    return nullptr;
  }
  void* handle =
      sOpenLibVulkan(RTLD_NOW | RTLD_LOCAL, ADRENOTOOLS_DRIVER_CUSTOM, nullptr, hook_lib_dir,
                     custom_driver_dir, custom_driver_name, nullptr, nullptr);
  if (!handle) {
    return nullptr;
  }
  void* gipa = dlsym(handle, "vkGetInstanceProcAddr");
  if (!gipa) {
    dlclose(handle);
    return nullptr;
  }
  if (out_get_instance_proc_addr) {
    *out_get_instance_proc_addr = gipa;
  }
  return handle;
}

}  // extern "C"
