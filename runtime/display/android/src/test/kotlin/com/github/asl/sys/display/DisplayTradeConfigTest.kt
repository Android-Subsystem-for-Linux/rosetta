package com.github.asl.sys.display

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.fail
import org.junit.Test

class DisplayTradeConfigTest {
    @Test
    fun parsesContainerIdOnly() {
        val config = DisplayTrade.parseLaunchConfig("""{"containerId":"moby:abc123"}""")
        assertEquals("moby:abc123", config.containerId)
        assertNull(config.vulkanDriverPath)
    }

    @Test
    fun parsesCustomVulkanDriverPath() {
        val path = "/data/user/0/com.github.asl.rosetta/files/drivers/vulkan.ad07xx.so"
        val config = DisplayTrade.parseLaunchConfig(
            """{"containerId":"moby:abc123","vulkanDriverPath":"$path"}""",
        )
        assertEquals("moby:abc123", config.containerId)
        assertEquals(path, config.vulkanDriverPath)
    }

    @Test
    fun rejectsMalformedOrInvalidLaunchConfig() {
        val invalid = listOf(
            "moby:legacy-bare-string",
            """{"containerId":""}""",
            """{"containerId":"moby:abc","unknown":true}""",
            """{"containerId":"moby:abc","vulkanDriverPath":""}""",
            """{"containerId":"moby:abc","vulkanDriverPath":"relative/vulkan.so"}""",
            """{"containerId":"moby:abc","vulkanDriverPath":"/data/drivers/"}""",
            """{"containerId":"moby:abc","vulkanDriverPath":"/data/../vulkan.so"}""",
            """{"containerId":"moby:abc","vulkanDriverPath":"/data/."}""",
        )
        for (raw in invalid) {
            try {
                DisplayTrade.parseLaunchConfig(raw)
                fail("Expected parseLaunchConfig to reject: $raw")
            } catch (_: Exception) {
            }
        }
    }
}
