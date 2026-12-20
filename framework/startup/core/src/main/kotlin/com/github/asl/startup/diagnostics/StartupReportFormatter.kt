package com.github.asl.startup.diagnostics

import com.github.asl.startup.StartupStats
import java.util.Locale

/** Formats [StartupStats] into a human-readable Logcat summary table. */
object StartupReportFormatter {
    fun formatSummary(stats: StartupStats): String {
        val criticalPath = stats.criticalPath()
        val criticalNames = criticalPath.mapTo(HashSet()) { it.name }

        return buildString {
            appendLine("=== Startup Report ===")
            appendLine("Trigger : ${stats.trigger}")
            appendLine("Process : ${stats.processName}")
            val totalMs = formatMs(stats.totalDuration.inWholeNanoseconds)
            appendLine(
                "Total   : $totalMs (${stats.tasks.size} tasks, ${stats.failedTasks.size} failed)",
            )
            if (criticalPath.isNotEmpty()) {
                val cpNanos = criticalPath.sumOf { it.selfDuration.inWholeNanoseconds }
                val path = criticalPath.joinToString(" -> ") { it.name }
                appendLine("Critical: $path (self sum ${formatMs(cpNanos)})")
            }
            if (stats.tasks.isEmpty()) {
                appendLine("(no tasks executed)")
                return@buildString
            }

            appendLine(DIVIDER)
            appendLine(
                String.format(
                    Locale.US,
                    ROW_FORMAT,
                    "",
                    "TASK",
                    "STATUS",
                    "SELF",
                    "WAIT",
                    "TOTAL",
                    "THREAD",
                ),
            )
            appendLine(DIVIDER)
            for (record in stats.tasks) {
                val marker = if (record.name in criticalNames) "*" else " "
                appendLine(
                    String.format(
                        Locale.US,
                        ROW_FORMAT,
                        marker,
                        record.name,
                        record.status.name,
                        formatMs(record.selfDuration.inWholeNanoseconds),
                        formatMs(record.waitDuration.inWholeNanoseconds),
                        formatMs(record.totalDuration.inWholeNanoseconds),
                        record.threadName,
                    ),
                )
                if (record.error != null) {
                    appendLine("   -> error: ${formatError(record.error)}")
                }
            }
            appendLine(DIVIDER)
        }
    }

    private fun formatError(error: Throwable): String =
        "${error::class.java.simpleName}: ${error.message}"

    private fun formatMs(nanos: Long): String =
        String.format(Locale.US, "%.2fms", nanos / 1_000_000.0)

    private const val ROW_FORMAT = "%-1s %-24s %-10s %10s %10s %10s  %s"
    private const val DIVIDER =
        "--------------------------------------------------------------------------------"
}
