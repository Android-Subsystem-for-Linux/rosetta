package com.github.rosetta.startup

import com.github.rosetta.startup.task.TaskOutcome
import com.github.rosetta.startup.task.TaskTimeoutException
import java.util.concurrent.ConcurrentHashMap
import kotlin.time.Duration
import kotlin.time.Duration.Companion.nanoseconds

/**
 * Per-trigger-invocation telemetry collector propagated via [com.github.rosetta.startup.coroutines.RootContext].
 * Captures both explicitly triggered and transitive upstream tasks, recording each at most once.
 */
internal class RunSession(
    private val trigger: String,
    private val triggerStartNanos: Long,
    private val listeners: Set<StartupListener>,
) {
    private val records = ConcurrentHashMap<String, TaskRecord>()

    private inline fun notifyListeners(action: (StartupListener) -> Unit) {
        listeners.forEach { listener ->
            try {
                action(listener)
            } catch (e: Error) {
                throw e
            } catch (_: Throwable) {
                // Isolate listener exceptions so observability hooks never break startup.
            }
        }
    }

    fun notifyTriggerStart(taskNames: List<String>) {
        notifyListeners { it.onTriggerStart(trigger, taskNames) }
    }

    fun notifyTaskStart(taskName: String, threadName: String) {
        notifyListeners { it.onTaskStart(trigger, taskName, threadName) }
    }

    fun recordSuccess(
        name: String,
        dependencies: List<String>,
        failurePolicy: FailurePolicy,
        outcome: TaskOutcome<*>,
    ) {
        val startMark = (outcome.scheduleNanos - triggerStartNanos).coerceAtLeast(0L)
        val execStartMark = (outcome.execStartNanos - triggerStartNanos).coerceAtLeast(startMark)
        val endMark = (outcome.endNanos - triggerStartNanos).coerceAtLeast(execStartMark)
        val record = TaskRecord(
            name = name,
            status = TaskStatus.SUCCEEDED,
            dependencies = dependencies,
            startMarkNanos = startMark,
            execStartMarkNanos = execStartMark,
            endMarkNanos = endMark,
            waitDuration = outcome.waitNanos.nanoseconds,
            selfDuration = outcome.selfNanos.nanoseconds,
            totalDuration = (outcome.endNanos - outcome.scheduleNanos).coerceAtLeast(
                0L,
            ).nanoseconds,
            threadName = outcome.threadName,
            threadId = outcome.threadId,
            failurePolicy = failurePolicy,
            error = null,
        )
        if (records.putIfAbsent(name, record) == null) {
            notifyListeners { it.onTaskComplete(trigger, record) }
        }
    }

    @Suppress("DEPRECATION") // Thread.id is required on Android API 29–35 (threadId() is API 36+).
    fun recordCachedIfAbsent(
        name: String,
        dependencies: List<String>,
        failurePolicy: FailurePolicy,
    ) {
        val nowMark = (System.nanoTime() - triggerStartNanos).coerceAtLeast(0L)
        val thread = Thread.currentThread()
        val record = TaskRecord(
            name = name,
            status = TaskStatus.CACHED,
            dependencies = dependencies,
            startMarkNanos = nowMark,
            execStartMarkNanos = nowMark,
            endMarkNanos = nowMark,
            waitDuration = Duration.ZERO,
            selfDuration = Duration.ZERO,
            totalDuration = Duration.ZERO,
            threadName = thread.name,
            threadId = thread.id,
            failurePolicy = failurePolicy,
            error = null,
        )
        if (records.putIfAbsent(name, record) == null) {
            notifyListeners { it.onTaskComplete(trigger, record) }
        }
    }

    fun recordFailure(
        name: String,
        dependencies: List<String>,
        failurePolicy: FailurePolicy,
        scheduleNanos: Long,
        execStartNanos: Long,
        endNanos: Long,
        threadName: String,
        threadId: Long,
        error: Throwable,
    ) {
        val startMark = (scheduleNanos - triggerStartNanos).coerceAtLeast(0L)
        val execStartMark = (execStartNanos - triggerStartNanos).coerceAtLeast(startMark)
        val endMark = (endNanos - triggerStartNanos).coerceAtLeast(execStartMark)
        val status = if (error is TaskTimeoutException) TaskStatus.TIMED_OUT else TaskStatus.FAILED
        val record = TaskRecord(
            name = name,
            status = status,
            dependencies = dependencies,
            startMarkNanos = startMark,
            execStartMarkNanos = execStartMark,
            endMarkNanos = endMark,
            waitDuration = (execStartNanos - scheduleNanos).coerceAtLeast(0L).nanoseconds,
            selfDuration = (endNanos - execStartNanos).coerceAtLeast(0L).nanoseconds,
            totalDuration = (endNanos - scheduleNanos).coerceAtLeast(0L).nanoseconds,
            threadName = threadName,
            threadId = threadId,
            failurePolicy = failurePolicy,
            error = error,
        )
        if (records.putIfAbsent(name, record) == null) {
            notifyListeners { it.onTaskFailed(trigger, record, error) }
        }
    }

    @Suppress("DEPRECATION") // Thread.id is required on Android API 29–35 (threadId() is API 36+).
    fun recordFailureIfAbsent(
        name: String,
        dependencies: List<String>,
        failurePolicy: FailurePolicy,
        error: Throwable,
    ) {
        if (records.containsKey(name)) return
        val now = System.nanoTime()
        val thread = Thread.currentThread()
        recordFailure(
            name = name,
            dependencies = dependencies,
            failurePolicy = failurePolicy,
            scheduleNanos = now,
            execStartNanos = now,
            endNanos = now,
            threadName = thread.name,
            threadId = thread.id,
            error = error,
        )
    }

    fun snapshotRecords(): List<TaskRecord> = records.values.sortedWith(
        compareBy<TaskRecord> { it.execStartMarkNanos }
            .thenBy { it.startMarkNanos }
            .thenBy { it.name },
    )

    fun notifyTriggerComplete(stats: StartupStats) {
        notifyListeners { it.onTriggerComplete(stats) }
    }
}
