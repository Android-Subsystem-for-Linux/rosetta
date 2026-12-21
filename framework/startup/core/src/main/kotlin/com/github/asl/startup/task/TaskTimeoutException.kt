package com.github.asl.startup.task

/**
 * Thrown when a startup task exceeds its configured [com.github.asl.startup.Task.timeoutMs].
 * Distinct from [kotlinx.coroutines.CancellationException] so task timeouts respect
 * [com.github.asl.startup.FailurePolicy.ISOLATE].
 */
class TaskTimeoutException(val taskName: String, val timeoutMs: Long, cause: Throwable? = null) :
    RuntimeException(
        if (timeoutMs > 0L) {
            "Startup task '$taskName' timed out after ${timeoutMs}ms"
        } else {
            "Startup task '$taskName' timed out" + cause?.message?.let { ": $it" }.orEmpty()
        },
        cause,
    )
