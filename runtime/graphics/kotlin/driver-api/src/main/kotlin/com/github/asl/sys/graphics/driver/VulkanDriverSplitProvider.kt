package com.github.asl.sys.graphics.driver

/** SPI marker published by optional Vulkan driver feature splits for runtime discovery. */
interface VulkanDriverSplitProvider {
    val splitName: String
}
