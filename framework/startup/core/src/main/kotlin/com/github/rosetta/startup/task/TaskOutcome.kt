package com.github.rosetta.startup.task

/** Memoized output and monotonic timing measurements of a completed [TaskCompute]. */
data class TaskOutcome<T>(
    val result: T,
    val scheduleNanos: Long,
    val execStartNanos: Long,
    val endNanos: Long,
    val threadName: String,
    val threadId: Long,
    val executedInRunId: Long,
) {
    val waitNanos: Long
        get() = (execStartNanos - scheduleNanos).coerceAtLeast(0L)

    val selfNanos: Long
        get() = (endNanos - execStartNanos).coerceAtLeast(0L)
}
