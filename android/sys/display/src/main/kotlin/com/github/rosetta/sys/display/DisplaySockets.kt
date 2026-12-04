package com.github.rosetta.sys.display

import android.content.Context
import java.io.File
import java.security.MessageDigest

/**
 * Deterministic short host socket directory for a container's display session.
 * Matches `core/pkg/engine/runtime.go`: `<filesDir>/display/<sha256(containerId)[0..24]>`
 * so `<dir>/{gpu,control,input}` always stays well below Linux's 108-byte `sun_path` limit.
 */
object DisplaySockets {
    @JvmStatic
    fun socketDirectory(context: Context, containerId: String): File {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        val digest = MessageDigest.getInstance(
            "SHA-256",
        ).digest(containerId.toByteArray(Charsets.UTF_8))
        val shortHash = buildString(24) {
            for (i in 0 until 12) {
                val value = digest[i].toInt() and 0xff
                append(HEX[value ushr 4])
                append(HEX[value and 0x0f])
            }
        }
        return File(context.filesDir, "display/$shortHash")
    }

    @JvmStatic
    fun workerName(containerId: String): String = "display:$containerId"

    private const val HEX = "0123456789abcdef"
}
