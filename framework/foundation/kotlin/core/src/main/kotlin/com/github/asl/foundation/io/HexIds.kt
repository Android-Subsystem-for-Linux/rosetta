package com.github.asl.foundation.io

import java.io.File
import java.security.MessageDigest

/** Stable truncated cryptographic hex identifiers shared across runtime domains. */
object HexIds {
    private const val HEX_16_BYTES = 8
    private const val HEX_32_BYTES = 16
    private const val STREAM_BUFFER_BYTES = 64 * 1024

    /** Returns the lowercase 16-character hex prefix of `SHA-256(value.toByteArray(UTF_8))`. */
    fun sha256Hex16(value: String): String = MessageDigest.getInstance("SHA-256")
        .digest(value.toByteArray(Charsets.UTF_8))
        .toHexString(0, HEX_16_BYTES)

    /** Returns the lowercase 32-character hex prefix of `SHA-256(value.toByteArray(UTF_8))`. */
    fun sha256Hex32(value: String): String = MessageDigest.getInstance("SHA-256")
        .digest(value.toByteArray(Charsets.UTF_8))
        .toHexString(0, HEX_32_BYTES)

    /** Streams [file] and returns the lowercase 16-character hex prefix of its SHA-256 digest. */
    fun sha256Hex16(file: File): String {
        val digest = MessageDigest.getInstance("SHA-256")
        val buffer = ByteArray(STREAM_BUFFER_BYTES)
        file.inputStream().use { input ->
            while (true) {
                val read = input.read(buffer)
                if (read < 0) break
                digest.update(buffer, 0, read)
            }
        }
        return digest.digest().toHexString(0, HEX_16_BYTES)
    }
}
