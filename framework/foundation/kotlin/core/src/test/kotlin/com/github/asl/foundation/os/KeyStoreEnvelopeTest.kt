package com.github.asl.foundation.os

import com.github.asl.foundation.io.ensurePrivateParent
import java.io.File
import java.nio.file.Files
import java.security.GeneralSecurityException
import java.security.SecureRandom
import javax.crypto.SecretKey
import javax.crypto.spec.SecretKeySpec
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class KeyStoreEnvelopeTest {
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
    fun roundTripSealsAndUnsealsWithRandomIv() {
        val envelope = KeyStoreEnvelope(InMemoryKeyProvider())
        val plaintext = "webui-secret-payload".toByteArray(Charsets.UTF_8)
        val aad = "asl.rosetta.webui.secrets.v1".toByteArray(Charsets.UTF_8)

        val first = envelope.seal("alias-1", plaintext, aad)
        val second = envelope.seal("alias-1", plaintext, aad)
        assertFalse(
            "Fresh random IV must produce distinct ciphertexts",
            first.contentEquals(second),
        )
        assertArrayEquals(plaintext, envelope.unseal("alias-1", first, aad))
        assertArrayEquals(plaintext, envelope.unseal("alias-1", second, aad))
    }

    @Test
    fun rejectsWrongAadWrongAliasTamperingAndDeletedKey() {
        val provider = InMemoryKeyProvider()
        val envelope = KeyStoreEnvelope(provider)
        val plaintext = "tpm-nvram-state".toByteArray(Charsets.UTF_8)
        val aad = "c:deadbeef:permall".toByteArray(Charsets.UTF_8)

        val sealed = envelope.seal("asl.tpm.c.deadbeef", plaintext, aad)

        assertThrows(GeneralSecurityException::class.java) {
            envelope.unseal("asl.tpm.c.deadbeef", sealed, "c:deadbeef:savestate".toByteArray())
        }

        provider.getOrCreateKey("asl.tpm.c.other")
        assertThrows(GeneralSecurityException::class.java) {
            envelope.unseal("asl.tpm.c.other", sealed, aad)
        }

        val tampered = sealed.copyOf()
        tampered[tampered.lastIndex] = (tampered[tampered.lastIndex].toInt() xor 0x01).toByte()
        assertThrows(GeneralSecurityException::class.java) {
            envelope.unseal("asl.tpm.c.deadbeef", tampered, aad)
        }

        envelope.deleteKey("asl.tpm.c.deadbeef")
        assertThrows(GeneralSecurityException::class.java) {
            envelope.unseal("asl.tpm.c.deadbeef", sealed, aad)
        }
    }

    @Test
    fun ensurePrivateParentCreatesMissingDirectoryAndAppliesChmod() {
        val root = Files.createTempDirectory("keystore-private-parent-").toFile()
        try {
            val target = File(File(root, "nested/secrets"), "state.bin")
            val chmodTargets = ArrayList<File>()
            ensurePrivateParent(target) { dir -> chmodTargets.add(dir) }
            assertTrue(target.parentFile!!.isDirectory)
            assertEquals(listOf(target.parentFile!!), chmodTargets)
        } finally {
            root.deleteRecursively()
        }
    }
}
