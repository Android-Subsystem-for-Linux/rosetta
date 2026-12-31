package com.github.asl.foundation.os

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class AndroidCaCertStoreTest {
    @Test
    fun pemBundleFormatsBoundariesDedupsSortsAndRejectsEmpty() {
        val der47 = ByteArray(47) { (it + 1).toByte() }
        val der48 = ByteArray(48) { (it + 33).toByte() }
        val der49 = ByteArray(49) { (it + 65).toByte() }

        val first = AndroidCaCertStore.encodePemBundle(
            listOf(der49, der47, der48, der47.copyOf(), ByteArray(0)),
        )
        val second = AndroidCaCertStore.encodePemBundle(listOf(der48, der49, der47))
        assertArrayEquals(first, second)

        val pem = first.toString(Charsets.US_ASCII)
        assertFalse("PEM must use LF only", pem.contains('\r'))
        assertTrue(pem.endsWith("-----END CERTIFICATE-----\n"))

        // 48-byte DER = exact 64 base64 chars on 1 line with no trailing blank line.
        val lines48 = AndroidCaCertStore.encodePemBundle(listOf(der48))
            .toString(Charsets.US_ASCII)
            .split('\n')
        assertEquals(4, lines48.size)
        assertEquals("-----BEGIN CERTIFICATE-----", lines48[0])
        assertEquals(64, lines48[1].length)
        assertEquals("-----END CERTIFICATE-----", lines48[2])

        // 49-byte DER wraps onto a 2nd line of 4 chars.
        val lines49 = AndroidCaCertStore.encodePemBundle(listOf(der49))
            .toString(Charsets.US_ASCII)
            .split('\n')
        assertEquals(5, lines49.size)
        assertEquals(64, lines49[1].length)
        assertEquals(4, lines49[2].length)

        assertThrows(IllegalStateException::class.java) {
            AndroidCaCertStore.encodePemBundle(emptyList())
        }
    }
}
