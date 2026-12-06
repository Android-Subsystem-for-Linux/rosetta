package com.github.rosetta.startup

import kotlin.time.Duration.Companion.milliseconds
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class DiagnosticsTest {
    private fun sampleStats(): StartupStats {
        val logging = TaskRecord(
            name = "logging",
            status = TaskStatus.SUCCEEDED,
            dependencies = emptyList(),
            startMarkNanos = 0L,
            execStartMarkNanos = 0L,
            endMarkNanos = 10_000_000L,
            waitDuration = 0.milliseconds,
            selfDuration = 10.milliseconds,
            totalDuration = 10.milliseconds,
            threadName = "main",
            threadId = 1L,
            failurePolicy = FailurePolicy.FAIL_FAST,
        )
        val fastBranch = TaskRecord(
            name = "fast_branch",
            status = TaskStatus.SUCCEEDED,
            dependencies = listOf("logging"),
            startMarkNanos = 0L,
            execStartMarkNanos = 10_000_000L,
            endMarkNanos = 25_000_000L,
            waitDuration = 10.milliseconds,
            selfDuration = 15.milliseconds,
            totalDuration = 25.milliseconds,
            threadName = "DefaultDispatcher-1",
            threadId = 11L,
            failurePolicy = FailurePolicy.FAIL_FAST,
        )
        val slowBranch = TaskRecord(
            name = "slow_branch",
            status = TaskStatus.SUCCEEDED,
            dependencies = listOf("logging"),
            startMarkNanos = 0L,
            execStartMarkNanos = 10_000_000L,
            endMarkNanos = 90_000_000L,
            waitDuration = 10.milliseconds,
            selfDuration = 80.milliseconds,
            totalDuration = 90.milliseconds,
            threadName = "DefaultDispatcher-2",
            threadId = 12L,
            failurePolicy = FailurePolicy.FAIL_FAST,
        )
        val join = TaskRecord(
            name = "join",
            status = TaskStatus.SUCCEEDED,
            dependencies = listOf("fast_branch", "slow_branch"),
            startMarkNanos = 0L,
            execStartMarkNanos = 90_000_000L,
            endMarkNanos = 110_000_000L,
            waitDuration = 90.milliseconds,
            selfDuration = 20.milliseconds,
            totalDuration = 110.milliseconds,
            threadName = "main",
            threadId = 1L,
            failurePolicy = FailurePolicy.FAIL_FAST,
        )
        val optionalFail = TaskRecord(
            name = "optional_fail",
            status = TaskStatus.FAILED,
            dependencies = listOf("logging"),
            startMarkNanos = 0L,
            execStartMarkNanos = 10_000_000L,
            endMarkNanos = 15_000_000L,
            waitDuration = 10.milliseconds,
            selfDuration = 5.milliseconds,
            totalDuration = 15.milliseconds,
            threadName = "IO-1",
            threadId = 13L,
            failurePolicy = FailurePolicy.ISOLATE,
            error = IllegalStateException("quoted \"error\"\nline2"),
        )
        return StartupStats(
            trigger = Triggers.STARTUP,
            processName = "com.example.app",
            totalDuration = 110.milliseconds,
            tasks = listOf(logging, fastBranch, slowBranch, join, optionalFail),
        )
    }

    @Test
    fun criticalPathIdentifiesLongestSelfTimeDependencyChain() {
        val path = sampleStats().criticalPath().map { it.name }
        assertEquals(listOf("logging", "slow_branch", "join"), path)
    }

    @Test
    fun toSummaryStringIncludesCriticalPathTasksAndFailureDetails() {
        val summary = sampleStats().toSummaryString()
        assertTrue(summary.contains("Critical: logging -> slow_branch -> join"))
        assertTrue(summary.contains("* slow_branch"))
        assertTrue(summary.contains("optional_fail"))
        assertTrue(summary.contains("IllegalStateException"))
    }

    @Test
    fun toMermaidOutputsValidDagWithCriticalArrowsAndFailureClasses() {
        val mermaid = sampleStats().toMermaid()
        assertTrue(mermaid.startsWith("graph LR"))
        assertTrue(mermaid.contains("==>"))
        assertTrue(mermaid.contains("classDef critical"))
        assertTrue(mermaid.contains("classDef failed"))
    }

    @Test
    fun toChromeTraceJsonOutputsValidPerfettoTraceEventsWithEscapedStrings() {
        val json = sampleStats().toChromeTraceJson()
        assertTrue(json.contains("\"traceEvents\""))
        assertTrue(json.contains("\"ph\":\"M\""))
        assertTrue(json.contains("\"name\":\"thread_name\""))
        assertTrue(json.contains("\"cat\":\"startup,critical\""))
        assertTrue(json.contains("\\\"error\\\"\\nline2"))
    }
}
