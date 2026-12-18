package com.github.asl.sys.display

import android.content.Context
import java.io.File
import java.security.MessageDigest

/**
 * Deterministic short host socket directory for a container's display session.
 * Matches `runtime/core/sentry/pkg/engine/runtime.go`: `<dataDir>/run/display/<sha256(containerId)[0..16]>`
 * so `<dir>/gpu` and `<dir>/s/agent` stay well below Linux's 108-byte `sun_path` limit.
 */
object DisplaySockets {
    @JvmStatic
    fun socketDirectory(context: Context, containerId: String): File {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        val digest = MessageDigest.getInstance(
            "SHA-256",
        ).digest(containerId.toByteArray(Charsets.UTF_8))
        val shortHash = buildString(16) {
            for (i in 0 until 8) {
                val value = digest[i].toInt() and 0xff
                append(HEX[value ushr 4])
                append(HEX[value and 0x0f])
            }
        }
        return File(context.dataDir, "run/display/$shortHash")
    }

    @JvmStatic
    fun employeeName(containerId: String): String = "display:$containerId"

    @JvmStatic
    fun employeeNameCandidates(containerId: String): List<String> =
        listOf(employeeName("moby:$containerId"), employeeName(containerId))

    @JvmStatic
    fun containerIdFromEmployeeName(name: String): String =
        name.removePrefix("display:moby:").removePrefix("display:")

    private const val HEX = "0123456789abcdef"
}
