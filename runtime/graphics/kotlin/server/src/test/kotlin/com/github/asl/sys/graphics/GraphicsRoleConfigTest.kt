package com.github.asl.sys.graphics

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.fail
import org.junit.Test

class GraphicsRoleConfigTest {
    @Test
    fun acceptsContainerIdOnly() {
        val config = GraphicsArguments("moby:abc123")
        assertEquals("moby:abc123", config.containerId)
        assertNull(config.vulkanDriverPath)
    }

    @Test
    fun acceptsCustomVulkanDriverPath() {
        val path = "/data/user/0/com.github.asl.rosetta/files/drivers/vulkan.ad07xx.so"
        val config = GraphicsArguments("moby:abc123", path)
        assertEquals("moby:abc123", config.containerId)
        assertEquals(path, config.vulkanDriverPath)
    }

    @Test
    fun rejectsInvalidGraphicsArguments() {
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
                GraphicsArguments(containerId, driverPath)
                fail("Expected GraphicsArguments to reject: ($containerId, $driverPath)")
            } catch (_: IllegalArgumentException) {
            }
        }
    }
}
