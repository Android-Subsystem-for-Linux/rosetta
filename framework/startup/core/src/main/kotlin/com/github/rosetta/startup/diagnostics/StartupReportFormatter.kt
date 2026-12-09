package com.github.rosetta.startup.diagnostics

import com.github.rosetta.startup.StartupStats
import com.github.rosetta.startup.TaskStatus
import java.util.Locale

/**
 * Formats [StartupStats] into Logcat summary tables, Mermaid DAG diagrams, and Chrome Trace
 * Event Format JSON (compatible with Perfetto UI and `chrome://tracing`).
 */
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
                    "%-1s %-24s %-10s %10s %10s %10s  %s",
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
                        "%-1s %-24s %-10s %10s %10s %10s  %s",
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
                    val kind = record.error::class.java.simpleName
                    appendLine("   -> error: $kind: ${record.error.message}")
                }
            }
            appendLine(DIVIDER)
        }
    }

    fun formatMermaid(stats: StartupStats): String {
        val criticalNames = stats.criticalPath().mapTo(HashSet()) { it.name }
        val recordsByName = stats.tasks.associateBy { it.name }
        val nodeIds = HashMap<String, String>()

        fun nodeId(name: String): String = nodeIds.getOrPut(name) { "t${nodeIds.size}" }

        return buildString {
            appendLine("graph LR")
            for (record in stats.tasks) {
                val id = nodeId(record.name)
                val selfMs = formatMs(record.selfDuration.inWholeNanoseconds)
                val label = "${record.name}\\n$selfMs [${record.status.name}]"
                appendLine("    $id[\"${escapeMermaid(label)}\"]")
            }
            for (record in stats.tasks) {
                val targetId = nodeId(record.name)
                for (dep in record.dependencies) {
                    if (dep in recordsByName) {
                        val depId = nodeId(dep)
                        val arrow = if (dep in criticalNames && record.name in criticalNames) {
                            "==>"
                        } else {
                            "-->"
                        }
                        appendLine("    $depId $arrow $targetId")
                    }
                }
            }

            val criticalIds = stats.tasks
                .filter { it.name in criticalNames && it.status == TaskStatus.SUCCEEDED }
                .map { nodeId(it.name) }
            val failedIds = stats.failedTasks.map { nodeId(it.name) }
            val cachedIds = stats.tasks
                .filter { it.status == TaskStatus.CACHED }
                .map { nodeId(it.name) }

            if (criticalIds.isNotEmpty()) {
                appendLine(
                    "    classDef critical fill:#fff3cd,stroke:#f59f00,stroke-width:2px;",
                )
                appendLine("    class ${criticalIds.joinToString(",")} critical;")
            }
            if (failedIds.isNotEmpty()) {
                appendLine(
                    "    classDef failed fill:#ffe3e3,stroke:#e03131,stroke-width:2px;",
                )
                appendLine("    class ${failedIds.joinToString(",")} failed;")
            }
            if (cachedIds.isNotEmpty()) {
                appendLine(
                    "    classDef cached fill:#e9ecef,stroke:#868e96,stroke-dasharray:4 4;",
                )
                appendLine("    class ${cachedIds.joinToString(",")} cached;")
            }
        }
    }

    fun formatChromeTraceJson(stats: StartupStats): String {
        val criticalNames = stats.criticalPath().mapTo(HashSet()) { it.name }
        val events = ArrayList<String>()

        val seenThreads = LinkedHashMap<Long, String>()
        for (record in stats.tasks) {
            seenThreads.putIfAbsent(record.threadId, record.threadName)
        }
        for ((tid, tName) in seenThreads) {
            val args = """{"name":${jsonString(tName)}}"""
            events += """{"name":"thread_name","ph":"M","pid":1,"tid":$tid,"args":$args}"""
        }
        val procArgs = """{"name":${jsonString(stats.processName)}}"""
        events += """{"name":"process_name","ph":"M","pid":1,"tid":0,"args":$procArgs}"""

        for (record in stats.tasks) {
            val isCritical = record.name in criticalNames
            val cat = if (isCritical) "startup,critical" else "startup"
            val tsMicros = record.execStartMarkNanos / 1_000L
            val durMicros = record.selfDuration.inWholeMicroseconds.coerceAtLeast(1L)
            val depsJson = record.dependencies.joinToString(prefix = "[", postfix = "]") {
                jsonString(it)
            }
            val args = buildString {
                append("{")
                append("\"trigger\":${jsonString(stats.trigger)},")
                append("\"status\":${jsonString(record.status.name)},")
                append("\"waitMs\":${formatPlainMs(record.waitDuration.inWholeNanoseconds)},")
                append("\"selfMs\":${formatPlainMs(record.selfDuration.inWholeNanoseconds)},")
                append("\"totalMs\":${formatPlainMs(record.totalDuration.inWholeNanoseconds)},")
                append("\"critical\":$isCritical,")
                append("\"dependencies\":$depsJson")
                if (record.error != null) {
                    val detail = "${record.error::class.java.simpleName}: ${record.error.message}"
                    append(",\"error\":${jsonString(detail)}")
                }
                append("}")
            }
            val entry = """{"name":${jsonString(record.name)},"cat":${jsonString(cat)},""" +
                """"ph":"X","ts":$tsMicros,"dur":$durMicros,"pid":1,""" +
                """"tid":${record.threadId},"args":$args}"""
            events += entry
        }

        return buildString {
            appendLine("{")
            appendLine("  \"displayTimeUnit\": \"ms\",")
            appendLine("  \"traceEvents\": [")
            events.forEachIndexed { index, event ->
                val comma = if (index < events.lastIndex) "," else ""
                appendLine("    $event$comma")
            }
            appendLine("  ]")
            append("}")
        }
    }

    private fun formatMs(nanos: Long): String =
        String.format(Locale.US, "%.2fms", nanos / 1_000_000.0)

    private fun formatPlainMs(nanos: Long): String =
        String.format(Locale.US, "%.3f", nanos / 1_000_000.0)

    private fun escapeMermaid(value: String): String = value.replace("\"", "\\\"")

    private fun jsonString(value: String): String = buildString(value.length + 2) {
        append('"')
        for (ch in value) {
            when (ch) {
                '"' -> append("\\\"")

                '\\' -> append("\\\\")

                '\b' -> append("\\b")

                '\u000C' -> append("\\f")

                '\n' -> append("\\n")

                '\r' -> append("\\r")

                '\t' -> append("\\t")

                else -> if (ch.code < 0x20) {
                    append(String.format(Locale.US, "\\u%04x", ch.code))
                } else {
                    append(ch)
                }
            }
        }
        append('"')
    }

    private const val DIVIDER =
        "--------------------------------------------------------------------------------"
}
