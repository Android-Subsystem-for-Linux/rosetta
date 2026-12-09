package com.github.rosetta.startup.task

import com.github.rosetta.startup.FailurePolicy
import com.github.rosetta.startup.coroutines.RootContext
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive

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

        data class Running<T>(val deferred: CompletableDeferred<TaskOutcome<T>>) : State<T>

        data class Completed<T>(val outcome: TaskOutcome<T>) : State<T>

        data class Failed(
            val error: Throwable,
            val scheduleNanos: Long,
            val execStartNanos: Long,
            val endNanos: Long,
            val threadName: String,
            val threadId: Long,
            val executedInRunId: Long,
        ) : State<Nothing>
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

    /** Resets a settled (completed or failed) task back to idle; returns `true` if reset. */
    fun reset(): Boolean {
        while (true) {
            val current: State<T> = state.get()
            if (current is State.Idle || current is State.Running) return false
            if (state.compareAndSet(current, State.Idle)) return true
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
                    } catch (ce: CancellationException) {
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
            state.set(State.Completed(outcome))
            session?.recordSuccess(
                name = name,
                dependencies = dependencies,
                failurePolicy = failurePolicy,
                outcome = outcome,
            )
            running.deferred.complete(outcome)
            return outcome
        } catch (ce: CancellationException) {
            state.compareAndSet(running, State.Idle)
            running.deferred.cancel(ce)
            throw ce
        } catch (t: Throwable) {
            val endNanos = System.nanoTime()
            val currentThread = Thread.currentThread()
            val execStartNanos = if (scope.hasStartedExecution) scope.execStartNanos else endNanos
            val threadName = if (scope.hasStartedExecution) scope.threadName else currentThread.name
            val threadId = if (scope.hasStartedExecution) scope.threadId else currentThread.id

            val failed = State.Failed(
                error = t,
                scheduleNanos = scheduleNanos,
                execStartNanos = execStartNanos,
                endNanos = endNanos,
                threadName = threadName,
                threadId = threadId,
                executedInRunId = runId,
            )
            state.set(failed)
            session?.recordFailure(
                name = name,
                dependencies = dependencies,
                failurePolicy = failurePolicy,
                scheduleNanos = scheduleNanos,
                execStartNanos = execStartNanos,
                endNanos = endNanos,
                threadName = threadName,
                threadId = threadId,
                error = t,
            )
            running.deferred.completeExceptionally(t)
            throw t
        }
    }
}
