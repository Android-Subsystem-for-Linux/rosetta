package com.github.asl.startup.task

import com.github.asl.startup.FailurePolicy
import com.github.asl.startup.RunSession
import com.github.asl.startup.coroutines.RootContext
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.isActive

/**
 * Single-flight, memoized, suspend-aware computation node representing a startup task.
 *
 * Guarantees single-flight sharing among concurrent callers, lock-free cached reuse across
 * triggers, cancellation rollback without poisoning future runs, optional retry-on-failure, and
 * explicit [reset] for runtime recovery.
 */
class TaskCompute<T>(
    val name: String,
    val dependencies: List<String> = emptyList(),
    val failurePolicy: FailurePolicy = FailurePolicy.FAIL_FAST,
    val timeoutMs: Long = 0L,
    val retryOnFailure: Boolean = false,
    private val block: suspend TaskExecutionScope.() -> T,
) {
    private sealed interface State<out T> {
        data object Idle : State<Nothing>

        data class Running<T>(
            val deferred: CompletableDeferred<TaskOutcome<T>>,
            val invalidated: AtomicBoolean = AtomicBoolean(false),
        ) : State<T>

        data class Completed<T>(val outcome: TaskOutcome<T>) : State<T>

        data class Failed(val error: Throwable) : State<Nothing>
    }

    private val state = AtomicReference<State<T>>(State.Idle)

    /** Returns `true` if this task has completed successfully. */
    val isCompleted: Boolean
        get() = state.get() is State.Completed

    /** Returns `true` if this task's last attempt failed. */
    val isFailed: Boolean
        get() = state.get() is State.Failed

    /** Returns the cached output if completed, or `null` otherwise. */
    fun completedOrNull(): T? = (state.get() as? State.Completed<T>)?.outcome?.result

    /** Resets a settled task back to idle, or marks a running task so its result is not cached. */
    fun reset(): Boolean {
        while (true) {
            when (val current: State<T> = state.get()) {
                State.Idle -> return false

                is State.Running -> {
                    val marked = current.invalidated.compareAndSet(false, true)
                    // Re-check in case runTask settled while we marked invalidated.
                    if (state.get() === current) return marked
                }

                is State.Completed, is State.Failed -> {
                    if (state.compareAndSet(current, State.Idle)) return true
                }
            }
        }
    }

    /** Executes the task if not yet completed, or awaits/returns the single-flight cached outcome. */
    suspend operator fun invoke(): TaskOutcome<T> {
        while (true) {
            when (val current: State<T> = state.get()) {
                is State.Completed -> return current.outcome

                is State.Failed -> {
                    if (!retryOnFailure) throw current.error
                    val running = State.Running(CompletableDeferred<TaskOutcome<T>>())
                    if (state.compareAndSet(current, running)) return runTask(running)
                }

                is State.Running -> {
                    try {
                        return current.deferred.await()
                    } catch (_: CancellationException) {
                        // Propagate our own cancellation; if the original runner was cancelled
                        // externally, loop so an active waiter takes over execution.
                        currentCoroutineContext().ensureActive()
                    }
                }

                State.Idle -> {
                    val running = State.Running(CompletableDeferred<TaskOutcome<T>>())
                    if (state.compareAndSet(State.Idle, running)) return runTask(running)
                }
            }
        }
    }

    @Suppress("DEPRECATION") // Thread.id is required on Android API 29–35 (threadId() is API 36+).
    private suspend fun runTask(running: State.Running<T>): TaskOutcome<T> {
        val root = currentCoroutineContext()[RootContext]
        val runId = root?.runId ?: 0L
        val session = root?.session
        val scheduleNanos = System.nanoTime()
        val scope = TaskExecutionScope(
            taskName = name,
            timeoutMs = timeoutMs,
            session = session,
        )

        try {
            val value = scope.block()
            val endNanos = System.nanoTime()
            val currentThread = Thread.currentThread()
            val execStartNanos = if (scope.hasStartedExecution) {
                scope.execStartNanos
            } else {
                scheduleNanos
            }
            val threadName = if (scope.hasStartedExecution) scope.threadName else currentThread.name
            val threadId = if (scope.hasStartedExecution) scope.threadId else currentThread.id

            val outcome = TaskOutcome(
                result = value,
                scheduleNanos = scheduleNanos,
                execStartNanos = execStartNanos,
                endNanos = endNanos,
                threadName = threadName,
                threadId = threadId,
                executedInRunId = runId,
            )
            val nextState = if (running.invalidated.get()) State.Idle else State.Completed(outcome)
            state.compareAndSet(running, nextState)
            if (nextState is State.Completed && running.invalidated.get()) {
                state.compareAndSet(nextState, State.Idle)
            }
            session?.recordSuccess(
                name = name,
                dependencies = dependencies,
                failurePolicy = failurePolicy,
                outcome = outcome,
            )
            running.deferred.complete(outcome)
            return outcome
        } catch (ce: CancellationException) {
            if (ce is TimeoutCancellationException && currentCoroutineContext().isActive) {
                // Task-internal withTimeout fired while the caller coroutine is still active:
                // treat as a task timeout failure so ISOLATE, single-flight, and retryOnFailure hold.
                val timeoutError = TaskTimeoutException(name, 0L, ce)
                recordTaskFailure(running, scope, session, scheduleNanos, timeoutError)
                throw timeoutError
            }
            state.compareAndSet(running, State.Idle)
            running.deferred.cancel(ce)
            throw ce
        } catch (t: Throwable) {
            recordTaskFailure(running, scope, session, scheduleNanos, t)
            throw t
        }
    }

    @Suppress("DEPRECATION") // Thread.id is required on Android API 29–35 (threadId() is API 36+).
    private fun recordTaskFailure(
        running: State.Running<T>,
        scope: TaskExecutionScope,
        session: RunSession?,
        scheduleNanos: Long,
        error: Throwable,
    ) {
        val nextState = if (running.invalidated.get()) State.Idle else State.Failed(error)
        state.compareAndSet(running, nextState)
        if (nextState is State.Failed && running.invalidated.get()) {
            state.compareAndSet(nextState, State.Idle)
        }
        session?.let { activeSession ->
            val endNanos = System.nanoTime()
            val currentThread = Thread.currentThread()
            val execStartNanos = if (scope.hasStartedExecution) {
                scope.execStartNanos
            } else {
                endNanos
            }
            val threadName = if (scope.hasStartedExecution) {
                scope.threadName
            } else {
                currentThread.name
            }
            val threadId = if (scope.hasStartedExecution) scope.threadId else currentThread.id
            activeSession.recordFailure(
                name = name,
                dependencies = dependencies,
                failurePolicy = failurePolicy,
                scheduleNanos = scheduleNanos,
                execStartNanos = execStartNanos,
                endNanos = endNanos,
                threadName = threadName,
                threadId = threadId,
                error = error,
            )
        }
        running.deferred.completeExceptionally(error)
    }
}
