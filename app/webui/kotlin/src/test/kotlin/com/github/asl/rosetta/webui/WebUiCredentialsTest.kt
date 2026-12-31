package com.github.asl.rosetta.webui

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class WebUiCredentialsTest {
    @Test
    fun generatesStrongUniqueSecretsAndRoundTripsJson() {
        val first = WebUiCredentials.generateSecrets()
        val second = WebUiCredentials.generateSecrets()

        assertEquals("rosetta", first.username)
        assertTrue("Password too short: ${first.password.length}", first.password.length >= 24)
        assertTrue(first.password.any { it.isUpperCase() })
        assertTrue(first.password.any { it.isLowerCase() })
        assertTrue(first.password.any { it.isDigit() })
        assertTrue(first.password.any { !it.isLetterOrDigit() })
        assertTrue(first.encryptionKey.startsWith("hex:"))
        assertEquals(4 + 64, first.encryptionKey.length)
        assertNotEquals(first.password, second.password)
        assertNotEquals(first.encryptionKey, second.encryptionKey)

        val decoded = WebUiCredentials.decodeSecrets(WebUiCredentials.encodeSecrets(first))
        assertEquals(first, decoded)
    }
}
