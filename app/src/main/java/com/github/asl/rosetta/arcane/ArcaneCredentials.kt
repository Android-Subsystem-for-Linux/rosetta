package com.github.asl.rosetta.arcane

import android.content.Context
import android.system.Os
import android.system.OsConstants
import androidx.core.util.AtomicFile
import java.io.File
import java.io.FileNotFoundException
import java.security.SecureRandom
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/** Local admin credentials and encryption key generated once for the bundled Arcane container. */
object ArcaneCredentials {
    @Serializable
    data class Secrets(val username: String, val password: String, val encryptionKey: String)

    private const val FILE_NAME = "arcane-secrets.json"
    private const val DEFAULT_USERNAME = "rosetta"
    private const val UPPER = "ABCDEFGHJKLMNPQRSTUVWXYZ"
    private const val LOWER = "abcdefghijkmnopqrstuvwxyz"
    private const val DIGITS = "23456789"
    private const val SYMBOLS = "!@#%^&*-_=+"
    private const val ALL_CHARS = UPPER + LOWER + DIGITS + SYMBOLS

    fun loadOrCreate(context: Context): Secrets {
        val atomicFile = AtomicFile(File(context.filesDir, FILE_NAME))
        val existing = try {
            atomicFile.readFully().toString(Charsets.UTF_8)
        } catch (_: FileNotFoundException) {
            null
        }
        if (existing != null) {
            return Json.decodeFromString<Secrets>(existing)
        }
        val random = SecureRandom()
        val chars = mutableListOf(
            UPPER[random.nextInt(UPPER.length)],
            LOWER[random.nextInt(LOWER.length)],
            DIGITS[random.nextInt(DIGITS.length)],
            SYMBOLS[random.nextInt(SYMBOLS.length)],
        )
        repeat(20) { chars.add(ALL_CHARS[random.nextInt(ALL_CHARS.length)]) }
        chars.shuffle(random)
        val password = chars.joinToString("")
        val keyBytes = ByteArray(32).also(random::nextBytes)
        val encryptionKey = "hex:${keyBytes.toHexString()}"
        val secrets = Secrets(DEFAULT_USERNAME, password, encryptionKey)
        val payload = (Json.encodeToString(secrets) + "\n").toByteArray(Charsets.UTF_8)
        val stream = atomicFile.startWrite()
        try {
            Os.fchmod(stream.fd, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
            stream.write(payload)
            atomicFile.finishWrite(stream)
        } catch (error: Throwable) {
            atomicFile.failWrite(stream)
            throw error
        }
        return secrets
    }
}
