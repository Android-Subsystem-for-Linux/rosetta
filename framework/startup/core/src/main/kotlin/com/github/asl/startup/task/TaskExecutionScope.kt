package com.github.asl.startup.task

import com.github.asl.startup.RunSession
import com.github.asl.startup.coroutines.TaskExecutionContext
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Execution scope passed to [TaskCompute]'s computation lambda to separate upstream dependency
 * awaiting from the task's own body execution.
 */
class TaskExecutionScope internal constructor(
    private val taskName: String,
    private val timeoutMs: Long,
    private val session: RunSession?,
) {
    private class ResultBox<T>(val value: T)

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
    @Suppress("DEPRECATION") // Thread.id is required on Android API 29–35 (threadId() is API 36+).
    suspend fun <R> execute(body: suspend () -> R): R {
        val thread = Thread.currentThread()
        execStartNanos = System.nanoTime()
        threadName = thread.name
        threadId = thread.id
        hasStartedExecution = true
        session?.notifyTaskStart(taskName, threadName)

        return withContext(TaskExecutionContext(taskName)) {
            if (timeoutMs > 0L) {
                val boxed = withTimeoutOrNull(timeoutMs.milliseconds) { ResultBox(body()) }
                    ?: throw TaskTimeoutException(taskName, timeoutMs)
                boxed.value
            } else {
                body()
            }
        }
    }
}
