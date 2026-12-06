package com.github.rosetta.startup

import com.github.rosetta.startup.diagnostics.CriticalPathAnalyzer
import com.github.rosetta.startup.diagnostics.StartupReportFormatter
import kotlin.time.Duration

/** Complete telemetry snapshot produced by a trigger execution. */
data class StartupStats(
    val trigger: String,
    val processName: String,
    val totalDuration: Duration,
    val tasks: List<TaskRecord>,
) {
    /** Total wall-clock duration of the trigger in milliseconds. */
    val totalTimeMillis: Long
        get() = totalDuration.inWholeMilliseconds

    /** Tasks that failed or timed out during this trigger run. */
    val failedTasks: List<TaskRecord>
        get() = tasks.filter { it.status == TaskStatus.FAILED || it.status == TaskStatus.TIMED_OUT }

    /** Tasks that completed successfully (executed or cached) during this trigger run. */
    val succeededTasks: List<TaskRecord>
        get() = tasks.filter { it.status == TaskStatus.SUCCEEDED || it.status == TaskStatus.CACHED }

    /** Returns `true` if no tasks failed or timed out during this trigger run. */
    val isAllSucceeded: Boolean
        get() = failedTasks.isEmpty()

    /** Computes the critical path (longest self-time chain through the executed task DAG). */
    fun criticalPath(): List<TaskRecord> = CriticalPathAnalyzer.analyze(this)

    /** Formats a human-readable summary table suitable for Logcat inspection. */
    fun toSummaryString(): String = StartupReportFormatter.formatSummary(this)

    /** Exports the executed task DAG in Mermaid `graph LR` syntax. */
    fun toMermaid(): String = StartupReportFormatter.formatMermaid(this)

    /** Exports a Chrome Trace Event Format JSON timeline viewable in Perfetto UI. */
    fun toChromeTraceJson(): String = StartupReportFormatter.formatChromeTraceJson(this)
}
