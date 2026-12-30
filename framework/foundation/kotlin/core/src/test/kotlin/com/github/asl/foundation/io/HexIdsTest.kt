package com.github.asl.foundation.io

import java.security.MessageDigest
import org.junit.Assert.assertEquals
import org.junit.Test

class HexIdsTest {
    @Test
    fun sha256Hex16MatchesKnownVectorsAndUtf8Bytes() {
        assertEquals("e3b0c44298fc1c14", HexIds.sha256Hex16(""))
        assertEquals("ba7816bf8f01cfea", HexIds.sha256Hex16("abc"))

        val input = "容器-id-123"
        val digest = MessageDigest.getInstance("SHA-256")
            .digest(input.toByteArray(Charsets.UTF_8))
        val expected = digest.take(8).joinToString("") { "%02x".format(it) }
        assertEquals(expected, HexIds.sha256Hex16(input))
        assertEquals(16, expected.length)
    }
}
