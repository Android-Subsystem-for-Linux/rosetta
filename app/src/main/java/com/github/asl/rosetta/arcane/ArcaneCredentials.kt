package com.github.asl.rosetta.arcane

import android.content.Context
import android.system.Os
import android.system.OsConstants
import java.io.File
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
        val dir = context.filesDir
        val file = File(dir, FILE_NAME)
        if (file.isFile) {
            return Json.decodeFromString<Secrets>(file.readText())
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
        val encryptionKey = "hex:" + keyBytes.joinToString("") { "%02x".format(it) }
        val secrets = Secrets(DEFAULT_USERNAME, password, encryptionKey)
        val payload = Json.encodeToString(secrets) + "\n"
        val tmp = File.createTempFile("$FILE_NAME.", ".tmp", dir)
        try {
            Os.chmod(tmp.path, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
            tmp.writeText(payload)
            check(tmp.renameTo(file)) { "Cannot rename ${tmp.path} to ${file.path}" }
        } catch (error: Throwable) {
            tmp.delete()
            throw error
        }
        return secrets
    }
}
