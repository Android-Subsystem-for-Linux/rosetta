package com.github.asl.foundation.io

import java.nio.file.Files
import java.security.MessageDigest
import org.junit.Assert.assertEquals
import org.junit.Test

class HexIdsTest {
    @Test
    fun sha256Hex16AndHex32MatchKnownVectorsUtf8AndFiles() {
        assertEquals("e3b0c44298fc1c14", HexIds.sha256Hex16(""))
        assertEquals("ba7816bf8f01cfea", HexIds.sha256Hex16("abc"))
        assertEquals("ba7816bf8f01cfea414140de5dae2223", HexIds.sha256Hex32("abc"))

        val input = "容器-id-123"
        val digest = MessageDigest.getInstance("SHA-256")
            .digest(input.toByteArray(Charsets.UTF_8))
        val expected16 = digest.take(8).joinToString("") { "%02x".format(it) }
        val expected32 = digest.take(16).joinToString("") { "%02x".format(it) }
        assertEquals(expected16, HexIds.sha256Hex16(input))
        assertEquals(expected32, HexIds.sha256Hex32(input))

        val temp = Files.createTempFile("hex-ids-test-", ".bin").toFile()
        try {
            temp.writeBytes(input.toByteArray(Charsets.UTF_8))
            assertEquals(expected16, HexIds.sha256Hex16(temp))
        } finally {
            temp.delete()
        }
    }
}
