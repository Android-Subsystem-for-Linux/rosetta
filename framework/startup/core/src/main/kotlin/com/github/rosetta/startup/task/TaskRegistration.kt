package com.github.rosetta.startup.task

import com.github.rosetta.startup.FailurePolicy
import com.github.rosetta.startup.Processes
import com.github.rosetta.startup.Triggers

/**
 * Metadata and lazy factory for a registered startup task.
 *
 * Defers instantiation of [TaskCompute] (and any underlying DI dependencies) until the task is
 * actually activated in the current process.
 */
class TaskRegistration(
    val name: String,
    val triggers: Set<String> = setOf(Triggers.STARTUP),
    val processes: Set<String> = setOf(Processes.MAIN),
    val dependencies: List<String> = emptyList(),
    val failurePolicy: FailurePolicy = FailurePolicy.FAIL_FAST,
    val timeoutMs: Long = 0L,
    private val provider: () -> TaskCompute<*>,
) {
    private val computeLazy = lazy(LazyThreadSafetyMode.SYNCHRONIZED) { provider() }

    /** Obtains (lazily constructing on first call) the singleton [TaskCompute] for this task. */
    fun getCompute(): TaskCompute<*> = computeLazy.value

    internal fun getComputeIfInitialized(): TaskCompute<*>? =
        if (computeLazy.isInitialized()) computeLazy.value else null
}
