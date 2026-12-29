package com.github.asl.sys.graphics.driver.radv

import com.github.asl.sys.graphics.driver.VulkanDriverSplitProvider
import com.google.auto.service.AutoService

/** SPI marker published by the optional `graphics_radv` Vulkan driver feature split. */
@AutoService(VulkanDriverSplitProvider::class)
class RadvDriverSplitProvider : VulkanDriverSplitProvider {
    override val splitName: String = "graphics_radv"
}
