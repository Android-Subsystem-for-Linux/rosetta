#include <vulkan/vulkan.h>

/* Android API 29 libvulkan.so omits VK_KHR_display; vkmark's VulkanState::log_all_devices()
 * links against this symbol even when running offscreen without VK_KHR_display. */
VKAPI_ATTR VkResult VKAPI_CALL
vkGetPhysicalDeviceDisplayPropertiesKHR(VkPhysicalDevice physicalDevice, uint32_t* pPropertyCount,
                                        VkDisplayPropertiesKHR* pProperties) {
  (void)physicalDevice;
  (void)pProperties;
  if (pPropertyCount) {
    *pPropertyCount = 0;
  }
  return VK_ERROR_EXTENSION_NOT_PRESENT;
}
