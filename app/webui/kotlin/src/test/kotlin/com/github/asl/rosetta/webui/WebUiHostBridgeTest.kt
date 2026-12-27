package com.github.asl.rosetta.webui

import com.github.asl.rosetta.webui.gobind.webui.MemoryInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Test

class WebUiHostBridgeTest {
    @Test
    fun returnsZeroMemoryInfoWhenActivityManagerUnavailable() {
        var readerCalled = false
        val bridge = WebUiHostBridge(
            activityManagerProvider = { null },
            memoryInfoReader = {
                readerCalled = true
                MemoryInfo(totalBytes = 1L, availBytes = 1L)
            },
        )
        assertEquals(MemoryInfo(totalBytes = 0L, availBytes = 0L), bridge.memoryInfo())
        assertFalse(readerCalled)
    }
}
