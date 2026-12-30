package com.github.asl.foundation.io

import java.security.MessageDigest

/** Stable truncated cryptographic hex identifiers shared across runtime domains. */
object HexIds {
    private const val HEX_16_BYTES = 8

    /** Returns the lowercase 16-character hex prefix of `SHA-256(value.toByteArray(UTF_8))`. */
    fun sha256Hex16(value: String): String = MessageDigest.getInstance("SHA-256")
        .digest(value.toByteArray(Charsets.UTF_8))
        .toHexString(0, HEX_16_BYTES)
}
