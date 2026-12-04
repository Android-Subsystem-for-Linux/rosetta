package com.github.rosetta.startup.task

/**
 * Thrown when a startup task exceeds its configured [com.github.rosetta.startup.Task.timeoutMs].
 * Distinct from [kotlinx.coroutines.CancellationException] so task timeouts respect
 * [com.github.rosetta.startup.FailurePolicy.ISOLATE].
 */
class TaskTimeoutException(val taskName: String, val timeoutMs: Long, cause: Throwable? = null) :
    RuntimeException("Startup task '$taskName' timed out after ${timeoutMs}ms", cause)
