package com.github.asl.rosetta.webui

import com.github.asl.foundation.os.KeyStoreEnvelope
import java.io.File
import java.nio.file.Files
import java.security.SecureRandom
import javax.crypto.SecretKey
import javax.crypto.spec.SecretKeySpec
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class WebUiCredentialsTest {
    private class InMemoryKeyProvider : KeyStoreEnvelope.KeyProvider {
        private val random = SecureRandom()
        private val keys = LinkedHashMap<String, SecretKey>()

        override fun getOrCreateKey(alias: String): SecretKey = keys.getOrPut(alias) {
            val bytes = ByteArray(32).also(random::nextBytes)
            SecretKeySpec(bytes, "AES")
        }

        override fun getExistingKey(alias: String): SecretKey? = keys[alias]

        override fun deleteKey(alias: String) {
            keys.remove(alias)
        }
    }

    @Test
    fun createsStrongSecretsAndReloadsIdentically() {
        val dir = Files.createTempDirectory("webui-credentials-test").toFile()
        try {
            val file = File(dir, WebUiCredentials.FILE_NAME)
            val envelope = KeyStoreEnvelope(InMemoryKeyProvider())
            val first = WebUiCredentials.loadOrCreate(file, envelope)
            val second = WebUiCredentials.loadOrCreate(file, envelope)

            assertEquals(first, second)
            assertEquals("rosetta", first.username)
            assertTrue("Password too short: ${first.password.length}", first.password.length >= 24)
            assertTrue(first.password.any { it.isUpperCase() })
            assertTrue(first.password.any { it.isLowerCase() })
            assertTrue(first.password.any { it.isDigit() })
            assertTrue(first.password.any { !it.isLetterOrDigit() })
            assertTrue(first.encryptionKey.startsWith("hex:"))
            assertEquals(4 + 64, first.encryptionKey.length)
        } finally {
            dir.deleteRecursively()
        }
    }
}
