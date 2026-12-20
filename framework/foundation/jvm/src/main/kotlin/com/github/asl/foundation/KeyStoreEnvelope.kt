package com.github.asl.foundation

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.system.Os
import android.system.OsConstants
import androidx.core.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.security.GeneralSecurityException
import java.security.KeyStore
import java.util.Arrays
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * Hardware-backed AndroidKeyStore AES-256-GCM envelope encryption shared across subsystems
 * (Arcane local credentials, software TPM persistent blobs, and TPM checkpoint snapshots).
 *
 * Wire format: `[4B magic "ASLK"][1B version=1][1B ivLen][iv bytes][ciphertext || 16B GCM tag]`.
 */
class KeyStoreEnvelope(private val keyProvider: KeyProvider = AndroidKeyStoreProvider) {
    /** Provides or removes symmetric keys identified by alias (injectable for JVM tests). */
    interface KeyProvider {
        fun getOrCreateKey(alias: String): SecretKey

        fun getExistingKey(alias: String): SecretKey?

        fun deleteKey(alias: String)
    }

    /** Ensures the wrapping key for [alias] exists in the backing store. */
    fun ensureKey(alias: String) {
        require(alias.isNotEmpty()) { "KeyStore alias must not be empty" }
        keyProvider.getOrCreateKey(alias)
    }

    /** Encrypts [plaintext] under [alias] binding [aad] as GCM additional authenticated data. */
    fun seal(alias: String, plaintext: ByteArray, aad: ByteArray): ByteArray {
        require(alias.isNotEmpty()) { "KeyStore alias must not be empty" }
        require(aad.isNotEmpty()) { "GCM AAD must not be empty" }
        val key = keyProvider.getOrCreateKey(alias)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.ENCRYPT_MODE, key)
        val iv = cipher.iv
        require(iv != null && iv.isNotEmpty() && iv.size <= MAX_IV_LENGTH) {
            "Unexpected AES-GCM IV length: ${iv?.size}"
        }
        cipher.updateAAD(aad)
        val ciphertext = cipher.doFinal(plaintext)
        val output = ByteArray(HEADER_SIZE + iv.size + ciphertext.size)
        MAGIC.copyInto(output, destinationOffset = 0)
        output[VERSION_OFFSET] = FORMAT_VERSION
        output[IV_LEN_OFFSET] = iv.size.toByte()
        iv.copyInto(output, destinationOffset = HEADER_SIZE)
        ciphertext.copyInto(output, destinationOffset = HEADER_SIZE + iv.size)
        return output
    }

    /** Decrypts and authenticates [envelope] under [alias] and [aad]. */
    fun unseal(alias: String, envelope: ByteArray, aad: ByteArray): ByteArray {
        require(alias.isNotEmpty()) { "KeyStore alias must not be empty" }
        require(aad.isNotEmpty()) { "GCM AAD must not be empty" }
        if (envelope.size < HEADER_SIZE + MIN_IV_LENGTH + GCM_TAG_BYTES) {
            throw GeneralSecurityException("Encrypted envelope too short (${envelope.size} bytes)")
        }
        for (index in MAGIC.indices) {
            if (envelope[index] != MAGIC[index]) {
                throw GeneralSecurityException("Invalid encrypted envelope magic")
            }
        }
        val version = envelope[VERSION_OFFSET]
        if (version != FORMAT_VERSION) {
            throw GeneralSecurityException("Unsupported encrypted envelope version: $version")
        }
        val ivLen = envelope[IV_LEN_OFFSET].toInt() and BYTE_MASK
        val ciphertextOffset = HEADER_SIZE + ivLen
        if (ivLen < MIN_IV_LENGTH || envelope.size < ciphertextOffset + GCM_TAG_BYTES) {
            throw GeneralSecurityException(
                "Invalid encrypted envelope IV length $ivLen for ${envelope.size}-byte payload",
            )
        }
        val key = keyProvider.getExistingKey(alias)
            ?: throw GeneralSecurityException("Missing KeyStore key for alias '$alias'")
        val iv = Arrays.copyOfRange(envelope, HEADER_SIZE, ciphertextOffset)
        val cipher = Cipher.getInstance(TRANSFORMATION)
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(GCM_TAG_BITS, iv))
        cipher.updateAAD(aad)
        return cipher.doFinal(envelope, ciphertextOffset, envelope.size - ciphertextOffset)
    }

    /** Removes the key for [alias] from the backing store if present. */
    fun deleteKey(alias: String) {
        require(alias.isNotEmpty()) { "KeyStore alias must not be empty" }
        keyProvider.deleteKey(alias)
    }

    /** Encrypts [plaintext] and atomically writes the envelope to [file] with mode `0600`. */
    fun sealToFile(file: File, alias: String, plaintext: ByteArray, aad: ByteArray) {
        val parent = file.parentFile
        if (parent != null && !parent.isDirectory) {
            check(parent.mkdirs() || parent.isDirectory) {
                "Cannot create parent directory ${parent.path}"
            }
        }
        val envelope = seal(alias, plaintext, aad)
        val atomicFile = AtomicFile(file)
        val stream = atomicFile.startWrite()
        try {
            Os.fchmod(stream.fd, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
            stream.write(envelope)
            atomicFile.finishWrite(stream)
        } catch (error: Throwable) {
            atomicFile.failWrite(stream)
            throw error
        }
    }

    /** Reads and decrypts [file], returning `null` if the file does not exist. */
    fun unsealFileOrNull(file: File, alias: String, aad: ByteArray): ByteArray? {
        val raw = try {
            AtomicFile(file).readFully()
        } catch (_: FileNotFoundException) {
            return null
        }
        return unseal(alias, raw, aad)
    }

    private object AndroidKeyStoreProvider : KeyProvider {
        private const val PROVIDER = "AndroidKeyStore"
        private const val KEY_SIZE_BITS = 256
        private val lock = Any()

        override fun getOrCreateKey(alias: String): SecretKey = synchronized(lock) {
            val store = loadStore()
            (store.getKey(alias, null) as? SecretKey)?.let { return it }
            val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, PROVIDER)
            val spec = KeyGenParameterSpec.Builder(
                alias,
                KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
            )
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(KEY_SIZE_BITS)
                .setRandomizedEncryptionRequired(true)
                .build()
            generator.init(spec)
            generator.generateKey()
        }

        override fun getExistingKey(alias: String): SecretKey? = synchronized(lock) {
            loadStore().getKey(alias, null) as? SecretKey
        }

        override fun deleteKey(alias: String) = synchronized(lock) {
            val store = loadStore()
            if (store.containsAlias(alias)) {
                store.deleteEntry(alias)
            }
        }

        private fun loadStore(): KeyStore = KeyStore.getInstance(PROVIDER).apply { load(null) }
    }

    companion object {
        private val MAGIC = byteArrayOf(
            'A'.code.toByte(),
            'S'.code.toByte(),
            'L'.code.toByte(),
            'K'.code.toByte(),
        )
        private const val FORMAT_VERSION: Byte = 1
        private const val VERSION_OFFSET = 4
        private const val IV_LEN_OFFSET = 5
        private const val HEADER_SIZE = 6
        private const val MIN_IV_LENGTH = 12
        private const val MAX_IV_LENGTH = 255
        private const val GCM_TAG_BITS = 128
        private const val GCM_TAG_BYTES = 16
        private const val BYTE_MASK = 0xFF
        private const val TRANSFORMATION = "AES/GCM/NoPadding"
    }
}
