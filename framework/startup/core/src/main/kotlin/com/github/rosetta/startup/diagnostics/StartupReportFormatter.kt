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

            appendMermaidClass(
                criticalIds,
                "critical",
                "fill:#fff3cd,stroke:#f59f00,stroke-width:2px",
            )
            appendMermaidClass(
                failedIds,
                "failed",
                "fill:#ffe3e3,stroke:#e03131,stroke-width:2px",
            )
            appendMermaidClass(
                cachedIds,
                "cached",
                "fill:#e9ecef,stroke:#868e96,stroke-dasharray:4 4",
            )
        }
    }

    fun formatChromeTraceJson(stats: StartupStats): String {
        val criticalNames = stats.criticalPath().mapTo(HashSet()) { it.name }
        val seenThreads = LinkedHashMap<Long, String>()
        for (record in stats.tasks) {
            seenThreads.putIfAbsent(record.threadId, record.threadName)
        }

        return buildString {
            appendLine("{")
            appendLine("  \"displayTimeUnit\": \"ms\",")
            appendLine("  \"traceEvents\": [")
            var firstEvent = true

            fun beginEvent() {
                if (!firstEvent) appendLine(",")
                firstEvent = false
                append("    ")
            }

            for ((tid, tName) in seenThreads) {
                beginEvent()
                append("""{"name":"thread_name","ph":"M","pid":1,"tid":$tid,"args":{"name":""")
                append(jsonString(tName))
                append("}}")
            }
            beginEvent()
            append("""{"name":"process_name","ph":"M","pid":1,"tid":0,"args":{"name":""")
            append(jsonString(stats.processName))
            append("}}")

            for (record in stats.tasks) {
                val isCritical = record.name in criticalNames
                val cat = if (isCritical) "startup,critical" else "startup"
                val tsMicros = record.execStartMarkNanos / 1_000L
                val durMicros = record.selfDuration.inWholeMicroseconds.coerceAtLeast(1L)
                beginEvent()
                append("""{"name":${jsonString(record.name)},"cat":${jsonString(cat)},""")
                append(""""ph":"X","ts":$tsMicros,"dur":$durMicros,"pid":1,""")
                append(""""tid":${record.threadId},"args":{""")
                append(""""trigger":${jsonString(stats.trigger)},""")
                append(""""status":${jsonString(record.status.name)},""")
                append(""""waitMs":${formatPlainMs(record.waitDuration.inWholeNanoseconds)},""")
                append(""""selfMs":${formatPlainMs(record.selfDuration.inWholeNanoseconds)},""")
                append(""""totalMs":${formatPlainMs(record.totalDuration.inWholeNanoseconds)},""")
                append(""""critical":$isCritical,"dependencies":[""")
                record.dependencies.forEachIndexed { idx, dep ->
                    if (idx > 0) append(',')
                    append(jsonString(dep))
                }
                append(']')
                if (record.error != null) {
                    append(""","error":${jsonString(formatError(record.error))}""")
                }
                append("}}")
            }
            appendLine()
            appendLine("  ]")
            append("}")
        }
    }

    private fun StringBuilder.appendMermaidClass(ids: List<String>, name: String, style: String) {
        if (ids.isEmpty()) return
        appendLine("    classDef $name $style;")
        appendLine("    class ${ids.joinToString(",")} $name;")
    }

    private fun formatError(error: Throwable): String =
        "${error::class.java.simpleName}: ${error.message}"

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

    private const val ROW_FORMAT = "%-1s %-24s %-10s %10s %10s %10s  %s"
    private const val DIVIDER =
        "--------------------------------------------------------------------------------"
}
