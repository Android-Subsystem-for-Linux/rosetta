package com.github.asl.sys.graphics

import android.content.Context
import com.github.asl.foundation.io.HexIds
import java.io.File

/**
 * Deterministic short host socket directory for a container's graphics session.
 * Matches `runtime/engine/go/runtime.go`: `<dataDir>/run/graphics/<sha256(containerId)[0..16]>`
 * so `<dir>/gpu` and `<dir>/s/agent` stay well below Linux's 108-byte `sun_path` limit.
 */
object GraphicsSockets {
    private const val EMPLOYEE_PREFIX = "graphics:"

    @JvmStatic
    fun socketDirectory(context: Context, containerId: String): File {
        require(containerId.isNotEmpty()) { "containerId must not be empty" }
        val shortHash = HexIds.sha256Hex16(containerId)
        return File(context.dataDir, "run/graphics/$shortHash")
    }

    @JvmStatic
    fun employeeName(containerId: String): String = "$EMPLOYEE_PREFIX$containerId"

    @JvmStatic
    fun employeeNameCandidates(
        containerId: String,
        prefixes: List<String> = emptyList(),
    ): List<String> = prefixes.map { employeeName("$it$containerId") } + employeeName(containerId)

    @JvmStatic
    fun containerIdFromEmployeeName(name: String, prefixes: List<String> = emptyList()): String {
        val raw = name.removePrefix(EMPLOYEE_PREFIX)
        for (prefix in prefixes) {
            if (raw.startsWith(prefix)) {
                return raw.removePrefix(prefix)
            }
        }
        return raw
    }
}
