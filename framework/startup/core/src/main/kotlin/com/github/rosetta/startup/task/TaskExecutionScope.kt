package com.github.rosetta.startup.task

import com.github.rosetta.startup.RunSession
import com.github.rosetta.startup.coroutines.TaskExecutionContext
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/**
 * Execution scope passed to [TaskCompute]'s computation lambda to separate upstream dependency
 * awaiting from the task's own body execution.
 */
class TaskExecutionScope internal constructor(
    private val taskName: String,
    private val timeoutMs: Long,
    private val session: RunSession?,
) {
    internal var hasStartedExecution: Boolean = false
        private set

    internal var execStartNanos: Long = 0L
        private set

    internal var threadName: String = ""
        private set

    internal var threadId: Long = 0L
        private set

    /**
     * Marks the end of upstream dependency waiting and runs the task's own [body], applying
     * [TaskExecutionContext], listener notification, and optional per-task timeout.
     */
    @Suppress("DEPRECATION") // Thread.id is required on Android API 26–35 (threadId() is API 36+).
    suspend fun <R> execute(body: suspend () -> R): R {
        val thread = Thread.currentThread()
        execStartNanos = System.nanoTime()
        threadName = thread.name
        threadId = thread.id
        hasStartedExecution = true
        session?.notifyTaskStart(taskName, threadName)

        return withContext(TaskExecutionContext(taskName)) {
            if (timeoutMs > 0L) {
                try {
                    withTimeout(timeoutMs) { body() }
                } catch (e: TimeoutCancellationException) {
                    throw TaskTimeoutException(taskName, timeoutMs, e)
                }
            } else {
                body()
            }
        }
    }
}
