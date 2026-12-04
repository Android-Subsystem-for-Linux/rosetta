package com.github.rosetta.startup.process

import com.github.rosetta.startup.Processes

/** Matches an Android process name against configured [com.github.rosetta.startup.Trigger.processes] patterns. */
object ProcessMatcher {
    /**
     * Returns `true` if [currentProcessName] matches any pattern in [patterns].
     *
     * Supported patterns: [Processes.ALL] (`"*"`), [Processes.MAIN] (`""`), sub-process suffix
     * (`"daemon"` or `":daemon"`), or exact process name.
     */
    fun matches(patterns: Set<String>, packageName: String, currentProcessName: String): Boolean {
        if (patterns.isEmpty()) return false
        if (Processes.ALL in patterns) return true

        val processSuffix: String? = when {
            currentProcessName == packageName -> ""

            currentProcessName.startsWith("$packageName:") ->
                currentProcessName.removePrefix("$packageName:")

            else -> null
        }

        return patterns.any { rawPattern ->
            if (rawPattern == currentProcessName && rawPattern.isNotEmpty()) {
                return@any true
            }
            if (processSuffix != null) {
                rawPattern.removePrefix(":") == processSuffix
            } else {
                false
            }
        }
    }
}
