package com.github.asl.sys.graphics.panvk

import com.github.asl.sys.graphics.VulkanDriverSplitProvider
import com.google.auto.service.AutoService

/** SPI marker published by the optional `graphics_panvk` Vulkan driver feature split. */
@AutoService(VulkanDriverSplitProvider::class)
class PanvkDriverSplitProvider : VulkanDriverSplitProvider {
    override val splitName: String = "graphics_panvk"
}
