package com.github.asl.sys.graphics

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.fail
import org.junit.Test

class GraphicsArgumentsTest {
    @Test
    fun acceptsContainerIdOnly() {
        val config = GraphicsArguments("moby:abc123")
        assertEquals("moby:abc123", config.containerId)
        assertNull(config.vulkanDriverSpec)
    }

    @Test
    fun acceptsValidVulkanDriverSpecs() {
        val validSpecs = listOf(
            "system",
            "builtin:turnip",
            "builtin:panvk",
            "builtin:panvk-bifrost",
            "builtin:radv-xclipse",
            "builtin:a",
            "custom:0123456789abcdef",
            "/data/user/0/com.github.asl.rosetta/files/drivers/libvulkan_freedreno.so",
        )
        for (spec in validSpecs) {
            val config = GraphicsArguments("moby:abc123", spec)
            assertEquals("moby:abc123", config.containerId)
            assertEquals(spec, config.vulkanDriverSpec)
        }
    }

    @Test
    fun rejectsInvalidGraphicsArguments() {
        val invalid = listOf(
            "" to null,
            "moby:abc" to "",
            "moby:abc" to "builtin:",
            "moby:abc" to "builtin:Turnip",
            "moby:abc" to "builtin:-bad",
            "moby:abc" to "builtin:${"a".repeat(65)}",
            "moby:abc" to "custom:",
            "moby:abc" to "custom:0123456789ABCDEF",
            "moby:abc" to "custom:0123456789abcde",
            "moby:abc" to "custom:0123456789abcdef0",
            "moby:abc" to "relative/vulkan.so",
            "moby:abc" to "/data/drivers/",
            "moby:abc" to "/data/../vulkan.so",
            "moby:abc" to "/data/.",
            "moby:abc" to "/data/vulkan\u0000.so",
        )
        for ((containerId, driverSpec) in invalid) {
            try {
                GraphicsArguments(containerId, driverSpec)
                fail("Expected GraphicsArguments to reject: ($containerId, $driverSpec)")
            } catch (_: IllegalArgumentException) {
            }
        }
    }
}
