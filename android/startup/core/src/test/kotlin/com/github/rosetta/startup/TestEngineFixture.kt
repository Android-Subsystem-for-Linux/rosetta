package com.github.rosetta.startup

import com.github.rosetta.startup.task.TaskCompute
import com.github.rosetta.startup.task.TaskExecutionScope
import com.github.rosetta.startup.task.TaskRegistration

/** Test-only fixture helper for unit-testing [StartupEngine] internals in isolation. */
internal class TestEngineFixture(
    private val packageName: String,
    private val currentProcess: String = packageName,
) {
    private val registrations = LinkedHashMap<String, TaskRegistration>()
    private val listeners = LinkedHashSet<StartupListener>()
    private var mainThreadChecker: () -> Boolean = { true }

    fun mainThreadChecker(checker: () -> Boolean) {
        this.mainThreadChecker = checker
    }

    fun addListener(listener: StartupListener) {
        listeners.add(listener)
    }

    fun register(registration: TaskRegistration) {
        registrations[registration.name] = registration
    }

    fun <T> task(
        name: String,
        triggers: Set<String> = setOf(Triggers.STARTUP),
        processes: Set<String> = setOf(Processes.MAIN),
        dependencies: List<String> = emptyList(),
        failurePolicy: FailurePolicy = FailurePolicy.FAIL_FAST,
        timeoutMs: Long = 0L,
        retryOnFailure: Boolean = false,
        block: suspend TaskExecutionScope.() -> T,
    ): TaskCompute<T> {
        val compute = TaskCompute(
            name = name,
            dependencies = dependencies,
            failurePolicy = failurePolicy,
            timeoutMs = timeoutMs,
            retryOnFailure = retryOnFailure,
            block = block,
        )
        register(
            TaskRegistration(
                name = name,
                triggers = triggers,
                processes = processes,
                dependencies = dependencies,
                failurePolicy = failurePolicy,
                timeoutMs = timeoutMs,
                provider = { compute },
            ),
        )
        return compute
    }

    fun build(): StartupEngine = StartupEngine(
        registrations = registrations.toMap(),
        currentProcess = currentProcess,
        packageName = packageName,
        listeners = listeners.toSet(),
        mainThreadChecker = mainThreadChecker,
    )

    companion object {
        inline fun create(
            packageName: String,
            currentProcess: String = packageName,
            configure: TestEngineFixture.() -> Unit,
        ): StartupEngine = TestEngineFixture(packageName, currentProcess).apply(configure).build()
    }
}
