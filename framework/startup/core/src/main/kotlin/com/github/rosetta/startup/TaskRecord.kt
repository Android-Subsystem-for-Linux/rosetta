package com.github.rosetta.startup

import kotlin.time.Duration

/**
 * Timing, thread, dependency, and status record of a single task within a trigger run.
 *
 * Timestamps (`startMarkNanos`, `execStartMarkNanos`, `endMarkNanos`) are monotonic offsets in
 * nanoseconds relative to the enclosing trigger's start timestamp.
 */
data class TaskRecord(
    val name: String,
    val status: TaskStatus,
    val dependencies: List<String>,
    val startMarkNanos: Long,
    val execStartMarkNanos: Long,
    val endMarkNanos: Long,
    val waitDuration: Duration,
    val selfDuration: Duration,
    val totalDuration: Duration,
    val threadName: String,
    val threadId: Long,
    val failurePolicy: FailurePolicy,
    val error: Throwable? = null,
)
