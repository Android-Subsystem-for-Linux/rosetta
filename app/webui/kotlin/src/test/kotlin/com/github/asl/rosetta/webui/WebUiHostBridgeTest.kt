package com.github.asl.rosetta.webui

import com.github.asl.rosetta.webui.gobind.webui.MemoryInfo
import org.junit.Assert.assertEquals
import org.junit.Test

class WebUiHostBridgeTest {
    @Test
    fun forwardsMemoryInfoFromProvider() {
        val expected = MemoryInfo(
            totalBytes = 8L * 1024 * 1024 * 1024,
            availBytes = 3L * 1024 * 1024 * 1024,
        )
        val bridge = WebUiHostBridge { expected }
        assertEquals(expected, bridge.memoryInfo())
    }
}
