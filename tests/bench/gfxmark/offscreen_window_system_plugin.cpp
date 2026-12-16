// Offscreen vkmark WindowSystem plugin using triple-buffered DEVICE_LOCAL images and submit
// fences, without requiring VK_EXT_headless_surface (absent on Adreno 619 native Vulkan drivers).

#include "managed_resource.h"
#include "options.h"
#include "vulkan_image.h"
#include "vulkan_state.h"
#include "vulkan_wsi.h"
#include "window_system.h"
#include "window_system_plugin.h"

#include <algorithm>
#include <cctype>
#include <cstdint>
#include <memory>
#include <stdexcept>
#include <string>
#include <vector>

namespace {

constexpr uint32_t kNumImages = 3;

uint32_t find_graphics_queue_family(vk::PhysicalDevice const& pd) {
    auto const queues = pd.getQueueFamilyProperties();
    for (uint32_t i = 0; i < queues.size(); ++i) {
        if (queues[i].queueCount > 0 && (queues[i].queueFlags & vk::QueueFlagBits::eGraphics)) {
            return i;
        }
    }
    return UINT32_MAX;
}

uint32_t find_memory_type(
    vk::PhysicalDevice const& pd,
    uint32_t type_bits,
    vk::MemoryPropertyFlags flags) {
    auto const props = pd.getMemoryProperties();
    for (uint32_t i = 0; i < props.memoryTypeCount; ++i) {
        if ((type_bits & (1u << i)) != 0 &&
            (props.memoryTypes[i].propertyFlags & flags) == flags) {
            return i;
        }
    }
    throw std::runtime_error{"OffscreenWindowSystem: no matching Vulkan memory type"};
}

class OffscreenWindowSystem : public WindowSystem, public VulkanWSI {
public:
    OffscreenWindowSystem(vk::Extent2D extent, vk::Format format)
        : vk_extent{extent},
          vk_image_format{format == vk::Format::eUndefined ? vk::Format::eR8G8B8A8Unorm : format},
          vulkan{nullptr},
          current_frame{0} {}

    VulkanWSI& vulkan_wsi() override { return *this; }

    Extensions required_extensions() override {
        return {{}, {VK_KHR_SWAPCHAIN_EXTENSION_NAME}};
    }

    bool is_physical_device_supported(vk::PhysicalDevice const& pd) override {
        auto const props = pd.getProperties();
        if (props.deviceType == vk::PhysicalDeviceType::eCpu) {
            return false;
        }
        std::string name{props.deviceName.data()};
        std::transform(
            name.begin(),
            name.end(),
            name.begin(),
            [](unsigned char c) { return static_cast<char>(std::tolower(c)); });
        if (name.find("llvmpipe") != std::string::npos ||
            name.find("lavapipe") != std::string::npos ||
            name.find("swiftshader") != std::string::npos) {
            return false;
        }
        return find_graphics_queue_family(pd) != UINT32_MAX;
    }

    std::vector<uint32_t> physical_device_queue_family_indices(
        vk::PhysicalDevice const& pd) override {
        auto const idx = find_graphics_queue_family(pd);
        if (idx == UINT32_MAX) {
            return {};
        }
        return {idx};
    }

    void init_vulkan(VulkanState& vulkan_) override {
        vulkan = &vulkan_;
        auto dev = vulkan->device();
        auto pd = vulkan->physical_device();

        vk_images.reserve(kNumImages);
        vk_memories.reserve(kNumImages);
        vk_submit_fences.reserve(kNumImages);

        for (uint32_t i = 0; i < kNumImages; ++i) {
            auto const ici = vk::ImageCreateInfo{}
                                 .setImageType(vk::ImageType::e2D)
                                 .setFormat(vk_image_format)
                                 .setExtent(vk::Extent3D{vk_extent.width, vk_extent.height, 1})
                                 .setMipLevels(1)
                                 .setArrayLayers(1)
                                 .setSamples(vk::SampleCountFlagBits::e1)
                                 .setTiling(vk::ImageTiling::eOptimal)
                                 .setUsage(
                                     vk::ImageUsageFlagBits::eColorAttachment |
                                     vk::ImageUsageFlagBits::eTransferDst |
                                     vk::ImageUsageFlagBits::eTransferSrc)
                                 .setSharingMode(vk::SharingMode::eExclusive)
                                 .setInitialLayout(vk::ImageLayout::eUndefined);

            auto img = ManagedResource<vk::Image>{
                dev.createImage(ici),
                [dev](auto& handle) { dev.destroyImage(handle); }};

            auto const req = dev.getImageMemoryRequirements(img.raw);
            uint32_t mem_idx = 0;
            try {
                mem_idx = find_memory_type(
                    pd, req.memoryTypeBits, vk::MemoryPropertyFlagBits::eDeviceLocal);
            } catch (...) {
                mem_idx = find_memory_type(pd, req.memoryTypeBits, {});
            }

            auto const mai = vk::MemoryAllocateInfo{}
                                 .setAllocationSize(req.size)
                                 .setMemoryTypeIndex(mem_idx);

            auto mem = ManagedResource<vk::DeviceMemory>{
                dev.allocateMemory(mai),
                [dev](auto& handle) { dev.freeMemory(handle); }};

            dev.bindImageMemory(img.raw, mem.raw, 0);

            auto fence = ManagedResource<vk::Fence>{
                dev.createFence(vk::FenceCreateInfo{vk::FenceCreateFlagBits::eSignaled}),
                [dev](auto& handle) { dev.destroyFence(handle); }};

            vk_images.push_back(std::move(img));
            vk_memories.push_back(std::move(mem));
            vk_submit_fences.push_back(std::move(fence));
        }
        current_frame = 0;
    }

    void deinit_vulkan() override {
        if (vulkan) {
            vulkan->device().waitIdle();
        }
        vk_submit_fences.clear();
        vk_images.clear();
        vk_memories.clear();
    }

    VulkanImage next_vulkan_image() override {
        auto dev = vulkan->device();
        auto fence = vk_submit_fences[current_frame].raw;
        (void)dev.waitForFences(fence, true, UINT64_MAX);
        dev.resetFences(fence);
        return {
            current_frame,
            vk_images[current_frame].raw,
            vk_image_format,
            vk_extent,
            nullptr,
            fence};
    }

    void present_vulkan_image(VulkanImage const&) override {
        current_frame = (current_frame + 1) % kNumImages;
    }

    std::vector<VulkanImage> vulkan_images() override {
        std::vector<VulkanImage> out;
        out.reserve(kNumImages);
        for (uint32_t i = 0; i < kNumImages; ++i) {
            out.push_back(
                {i, vk_images[i].raw, vk_image_format, vk_extent, nullptr, vk_submit_fences[i].raw});
        }
        return out;
    }

    bool should_quit() override { return false; }

private:
    vk::Extent2D vk_extent;
    vk::Format vk_image_format;
    VulkanState* vulkan;
    uint32_t current_frame;
    std::vector<ManagedResource<vk::Image>> vk_images;
    std::vector<ManagedResource<vk::DeviceMemory>> vk_memories;
    std::vector<ManagedResource<vk::Fence>> vk_submit_fences;
};

} // namespace

void vkmark_window_system_load_options(Options&) {}

int vkmark_window_system_probe(Options const&) {
    return VKMARK_WINDOW_SYSTEM_PROBE_OK + 1;
}

std::unique_ptr<WindowSystem> vkmark_window_system_create(Options const& options) {
    vk::Extent2D size{800, 600};
    if (options.size.first > 0 && options.size.second > 0) {
        size.setWidth(static_cast<uint32_t>(options.size.first));
        size.setHeight(static_cast<uint32_t>(options.size.second));
    }
    return std::make_unique<OffscreenWindowSystem>(size, options.pixel_format);
}
