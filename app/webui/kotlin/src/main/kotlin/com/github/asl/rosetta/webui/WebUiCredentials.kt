package com.github.asl.rosetta.webui

import android.content.Context
import com.github.asl.foundation.os.KeyStoreEnvelope
import java.io.File
import java.security.SecureRandom
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Local admin credentials and encryption key generated once and sealed with AndroidKeyStore.
 * Read and written exclusively by the `:webui` process.
 */
object WebUiCredentials {
    @Serializable
    data class Secrets(val username: String, val password: String, val encryptionKey: String)

    const val FILE_NAME = "webui-secrets.enc"
    private const val KEYSTORE_ALIAS = "asl.rosetta.webui.secrets.v1"
    private val AAD = KEYSTORE_ALIAS.toByteArray(Charsets.UTF_8)
    private const val DEFAULT_USERNAME = "rosetta"
    private const val UPPER = "ABCDEFGHJKLMNPQRSTUVWXYZ"
    private const val LOWER = "abcdefghijkmnopqrstuvwxyz"
    private const val DIGITS = "23456789"
    private const val SYMBOLS = "!@#%^&*-_=+"
    private const val ALL_CHARS = UPPER + LOWER + DIGITS + SYMBOLS
    private const val PASSWORD_EXTRA_CHARS = 20
    private const val ENCRYPTION_KEY_BYTES = 32

    private val envelope = KeyStoreEnvelope()

    fun loadOrCreate(context: Context): Secrets = loadOrCreate(
        file = File(context.filesDir, FILE_NAME),
        envelope = envelope,
    )

    internal fun loadOrCreate(
        file: File,
        envelope: KeyStoreEnvelope,
        random: SecureRandom = SecureRandom(),
    ): Secrets {
        val existing = envelope.unsealFileOrNull(file, KEYSTORE_ALIAS, AAD)
        if (existing != null) {
            return Json.decodeFromString<Secrets>(existing.toString(Charsets.UTF_8))
        }
        val chars = mutableListOf(
            UPPER[random.nextInt(UPPER.length)],
            LOWER[random.nextInt(LOWER.length)],
            DIGITS[random.nextInt(DIGITS.length)],
            SYMBOLS[random.nextInt(SYMBOLS.length)],
        )
        repeat(PASSWORD_EXTRA_CHARS) { chars.add(ALL_CHARS[random.nextInt(ALL_CHARS.length)]) }
        chars.shuffle(random)
        val password = chars.joinToString("")
        val keyBytes = ByteArray(ENCRYPTION_KEY_BYTES).also(random::nextBytes)
        val encryptionKey = "hex:${keyBytes.toHexString()}"
        val secrets = Secrets(DEFAULT_USERNAME, password, encryptionKey)
        val payload = Json.encodeToString(secrets).toByteArray(Charsets.UTF_8)
        envelope.sealToFile(file, KEYSTORE_ALIAS, payload, AAD)
        return secrets
    }
}
