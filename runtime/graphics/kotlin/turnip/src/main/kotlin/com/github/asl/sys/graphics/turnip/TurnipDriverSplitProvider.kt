package com.github.asl.sys.graphics.turnip

import com.github.asl.sys.graphics.VulkanDriverSplitProvider
import com.google.auto.service.AutoService

/** SPI marker published by the optional `graphics_turnip` Vulkan driver feature split. */
@AutoService(VulkanDriverSplitProvider::class)
class TurnipDriverSplitProvider : VulkanDriverSplitProvider {
    override val splitName: String = "graphics_turnip"
}
