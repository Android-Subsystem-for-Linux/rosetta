package com.github.asl.foundation.os

import java.security.GeneralSecurityException
import java.security.SecureRandom
import javax.crypto.SecretKey
import javax.crypto.spec.SecretKeySpec
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Test

class KeyStoreEnvelopeTest {
    private val random = SecureRandom()

    private fun randomAes256Key(): SecretKey =
        SecretKeySpec(ByteArray(32).also(random::nextBytes), "AES")

    @Test
    fun roundTripSealsAndUnsealsWithRandomIv() {
        val key = randomAes256Key()
        val plaintext = "webui-secret-payload".toByteArray(Charsets.UTF_8)
        val aad = "asl.rosetta.webui.secrets.v1".toByteArray(Charsets.UTF_8)

        val first = KeyStoreEnvelope.sealWithKey(key, plaintext, aad)
        val second = KeyStoreEnvelope.sealWithKey(key, plaintext, aad)
        assertFalse(
            "Fresh random IV must produce distinct ciphertexts",
            first.contentEquals(second),
        )
        assertArrayEquals(plaintext, KeyStoreEnvelope.unsealWithKey(key, first, aad))
        assertArrayEquals(plaintext, KeyStoreEnvelope.unsealWithKey(key, second, aad))
    }

    @Test
    fun rejectsWrongAadWrongKeyTamperingAndMalformedHeaders() {
        val key = randomAes256Key()
        val otherKey = randomAes256Key()
        val plaintext = "tpm-nvram-state".toByteArray(Charsets.UTF_8)
        val aad = "c:deadbeef:permall".toByteArray(Charsets.UTF_8)

        val sealed = KeyStoreEnvelope.sealWithKey(key, plaintext, aad)

        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(key, sealed, "c:deadbeef:savestate".toByteArray())
        }
        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(otherKey, sealed, aad)
        }

        val tampered = sealed.copyOf().apply {
            this[lastIndex] = (this[lastIndex].toInt() xor 1).toByte()
        }
        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(key, tampered, aad)
        }

        val badMagic = sealed.copyOf().apply { this[0] = 'X'.code.toByte() }
        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(key, badMagic, aad)
        }

        val badVersion = sealed.copyOf().apply { this[4] = 2 }
        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(key, badVersion, aad)
        }

        val shortIv = sealed.copyOf().apply { this[5] = 8 }
        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(key, shortIv, aad)
        }

        assertThrows(GeneralSecurityException::class.java) {
            KeyStoreEnvelope.unsealWithKey(key, ByteArray(10), aad)
        }
    }
}
