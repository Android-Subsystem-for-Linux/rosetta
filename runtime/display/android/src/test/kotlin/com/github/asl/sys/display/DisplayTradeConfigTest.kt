package com.github.asl.sys.display

import com.github.asl.parcel.display.DisplayArguments
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.fail
import org.junit.Test

class DisplayTradeConfigTest {
    @Test
    fun acceptsContainerIdOnly() {
        val config = DisplayArguments("moby:abc123")
        assertEquals("moby:abc123", config.containerId)
        assertNull(config.vulkanDriverPath)
    }

    @Test
    fun acceptsCustomVulkanDriverPath() {
        val path = "/data/user/0/com.github.asl.rosetta/files/drivers/vulkan.ad07xx.so"
        val config = DisplayArguments("moby:abc123", path)
        assertEquals("moby:abc123", config.containerId)
        assertEquals(path, config.vulkanDriverPath)
    }

    @Test
    fun rejectsInvalidDisplayArguments() {
        val invalid = listOf(
            "" to null,
            "moby:abc" to "",
            "moby:abc" to "relative/vulkan.so",
            "moby:abc" to "/data/drivers/",
            "moby:abc" to "/data/../vulkan.so",
            "moby:abc" to "/data/.",
            "moby:abc" to "/data/vulkan\u0000.so",
        )
        for ((containerId, driverPath) in invalid) {
            try {
                DisplayArguments(containerId, driverPath)
                fail("Expected DisplayArguments to reject: ($containerId, $driverPath)")
            } catch (_: IllegalArgumentException) {
            }
        }
    }
}
