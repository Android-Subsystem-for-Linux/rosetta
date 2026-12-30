package com.github.asl.sys.graphics

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class GraphicsSocketsTest {
    @Test
    fun shouldBroadcastClipboardEnforces128KiBLimitAndTextMime() {
        assertTrue(
            GraphicsService.shouldBroadcastClipboard(
                "text/plain;charset=utf-8",
                ByteArray(GraphicsService.MAX_CLIPBOARD_BYTES) { 'a'.code.toByte() },
            ),
        )
        assertFalse(
            GraphicsService.shouldBroadcastClipboard(
                "text/plain;charset=utf-8",
                ByteArray(GraphicsService.MAX_CLIPBOARD_BYTES + 1) { 'a'.code.toByte() },
            ),
        )
        assertFalse(
            GraphicsService.shouldBroadcastClipboard("text/plain;charset=utf-8", ByteArray(0)),
        )
        assertFalse(
            GraphicsService.shouldBroadcastClipboard("image/png", byteArrayOf(1, 2, 3)),
        )
    }

    @Test
    fun employeeNameCandidatesUsesPlainContainerIdByDefault() {
        assertEquals(
            listOf("graphics:abc123"),
            GraphicsSockets.employeeNameCandidates("abc123"),
        )
    }

    @Test
    fun employeeNameCandidatesPrependsExplicitPrefixes() {
        assertEquals(
            listOf("graphics:moby:abc123", "graphics:abc123"),
            GraphicsSockets.employeeNameCandidates("abc123", prefixes = listOf("moby:")),
        )
    }

    @Test
    fun containerIdFromEmployeeNameStripsOnlyDeclaredPrefixes() {
        assertEquals(
            "moby:abc123",
            GraphicsSockets.containerIdFromEmployeeName("graphics:moby:abc123"),
        )
        assertEquals(
            "abc123",
            GraphicsSockets.containerIdFromEmployeeName(
                "graphics:moby:abc123",
                prefixes = listOf("moby:"),
            ),
        )
        assertEquals(
            "abc123",
            GraphicsSockets.containerIdFromEmployeeName(
                "graphics:abc123",
                prefixes = listOf("moby:"),
            ),
        )
    }
}
