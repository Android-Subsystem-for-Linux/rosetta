package com.github.asl.foundation.os

import android.os.Build

/** Device SoC identity and path-segment sanitization utilities. */
object DeviceSocInfo {
    private val NON_SAFE_CHARS = Regex("[^A-Za-z0-9._-]+")

    /**
     * Returns the device SoC model string (`Build.SOC_MODEL` on API 31+ when non-unknown, falling
     * back to `Build.BOARD` / `Build.HARDWARE` otherwise).
     */
    fun socModel(): String = resolveSocModel(
        sdkInt = Build.VERSION.SDK_INT,
        socModel = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) Build.SOC_MODEL else null,
        board = Build.BOARD,
        hardware = Build.HARDWARE,
    )

    internal fun resolveSocModel(
        sdkInt: Int,
        socModel: String?,
        board: String?,
        hardware: String?,
    ): String {
        val primary = if (sdkInt >= Build.VERSION_CODES.S) {
            socModel
                ?.trim()
                ?.takeUnless { it.isEmpty() || it.equals(Build.UNKNOWN, ignoreCase = true) }
                .orEmpty()
        } else {
            ""
        }
        return primary.ifEmpty {
            listOf(board?.trim().orEmpty(), hardware?.trim().orEmpty())
                .filter { it.isNotEmpty() && !it.equals(Build.UNKNOWN, ignoreCase = true) }
                .joinToString("-")
                .ifEmpty { Build.UNKNOWN }
        }
    }

    /** Sanitizes an arbitrary SoC/version token into a safe single path segment. */
    fun sanitizeSegment(raw: String): String {
        val cleaned = NON_SAFE_CHARS.replace(raw.trim(), "_").trim('_')
        return if (cleaned.isEmpty() || cleaned == "." || cleaned == "..") "unknown" else cleaned
    }
}
