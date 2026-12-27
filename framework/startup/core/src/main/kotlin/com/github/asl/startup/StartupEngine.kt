package com.github.asl.startup

import com.github.asl.startup.coroutines.RootContext
import com.github.asl.startup.process.ProcessMatcher
import com.github.asl.startup.task.TaskCompute
import com.github.asl.startup.task.TaskRegistration
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration.Companion.nanoseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext

/**
 * Core DI-agnostic startup orchestration engine.
 *
 * Manages multi-process filtering, asynchronous suspending triggers ([trigger] / [triggerAsync]),
 * on-demand task awaiting ([awaitTask]), transitive cache invalidation ([invalidate]), and full
 * execution telemetry ([StartupStats]).
 */
class StartupEngine(
    private val registrations: Map<String, TaskRegistration>,
    val currentProcess: String,
    val packageName: String,
    private val listeners: Set<StartupListener> = emptySet(),
) {
    private val runIdGenerator = AtomicLong(0L)
    private val tasksByTrigger: Map<String, List<TaskRegistration>> = buildTriggerIndex()
    private val dependentsByTask: Map<String, List<String>> = buildDependentsIndex()

    private fun buildDependentsIndex(): Map<String, List<String>> {
        val dependents = HashMap<String, MutableList<String>>()
        for (registration in registrations.values) {
            for (dep in registration.dependencies) {
                dependents.getOrPut(dep) { ArrayList() }.add(registration.name)
            }
        }
        return dependents
    }

    private fun buildTriggerIndex(): Map<String, List<TaskRegistration>> {
        val grouped = LinkedHashMap<String, MutableList<TaskRegistration>>()
        for (registration in registrations.values) {
            if (!ProcessMatcher.matches(registration.processes, packageName, currentProcess)) {
                continue
            }
            for (trigger in registration.triggers) {
                if (trigger.isNotEmpty()) {
                    grouped.getOrPut(trigger) { ArrayList() }.add(registration)
                }
            }
        }
        return grouped
    }

    /**
     * Non-blocking suspending trigger sharing the singleton [com.github.asl.startup.task.TaskCompute]
     * cache with [awaitTask].
     */
    suspend fun trigger(key: String = Triggers.STARTUP): StartupStats {
        val runId = runIdGenerator.incrementAndGet()
        val startNanos = System.nanoTime()
        val session = RunSession(
            trigger = key,
            triggerStartNanos = startNanos,
            listeners = listeners,
        )
        val rootContext = RootContext(trigger = key, runId = runId, session = session)
        val stats: StartupStats
        try {
            withContext(rootContext) {
                executeBatch(key = key, runId = runId, session = session)
            }
        } finally {
            val totalNanos = (System.nanoTime() - startNanos).coerceAtLeast(0L)
            stats = StartupStats(
                trigger = key,
                processName = currentProcess,
                totalDuration = totalNanos.nanoseconds,
                tasks = session.snapshotRecords(),
            ).also(session::notifyTriggerComplete)
        }
        return stats
    }

    /** Launches [trigger] asynchronously in [scope] and returns a [Deferred] of [StartupStats]. */
    fun triggerAsync(
        scope: CoroutineScope,
        key: String = Triggers.STARTUP,
    ): Deferred<StartupStats> = scope.async { trigger(key) }

    /**
     * Lazily executes (if not yet completed) and returns the output of the task registered under
     * [name].
     */
    @Suppress("UNCHECKED_CAST")
    suspend fun <T> awaitTask(name: String): T {
        val registration = registrations[name]
            ?: throw NoSuchElementException("No startup task registered with name '$name'")
        return registration.getCompute().invoke().result as T
    }

    /** Returns the cached output of [name] if it has already completed, without starting it. */
    @Suppress("UNCHECKED_CAST")
    fun <T> getCompletedOrNull(name: String): T? =
        computeIfConstructed(name)?.completedOrNull() as T?

    /**
     * Resets each named settled task and all transitive downstream dependents back to idle so
     * subsequent triggers or [awaitTask] calls re-execute only the affected subgraph. Never
     * instantiates tasks that have not been initialized yet.
     */
    fun invalidate(vararg names: String): Set<String> {
        val visited = LinkedHashSet<String>()
        val queue = ArrayDeque<String>()
        for (name in names) {
            if (name in registrations && visited.add(name)) queue.addLast(name)
        }
        while (queue.isNotEmpty()) {
            val current = queue.removeFirst()
            for (child in dependentsByTask[current].orEmpty()) {
                if (visited.add(child)) queue.addLast(child)
            }
        }
        // Reverse-propagate from already-initialized tasks inside the closed downstream subgraph
        // in a single O(V + E) pass so we never instantiate uninitialized tasks.
        val constructed = HashSet<String>()
        val reverseQueue = ArrayDeque<String>()
        for (name in visited) {
            if (registrations[name]?.getComputeIfInitialized() != null && constructed.add(name)) {
                reverseQueue.addLast(name)
            }
        }
        while (reverseQueue.isNotEmpty()) {
            val current = reverseQueue.removeFirst()
            for (dep in registrations[current]?.dependencies.orEmpty()) {
                if (dep in visited && constructed.add(dep)) {
                    reverseQueue.addLast(dep)
                }
            }
        }
        val invalidated = LinkedHashSet<String>()
        for (name in visited) {
            if (name in constructed && registrations[name]?.getCompute()?.reset() == true) {
                invalidated.add(name)
            }
        }
        return invalidated
    }

    /**
     * Returns [name]'s [TaskCompute] only if [name] or a transitive dependent has already been
     * materialized (meaning Dagger has already instantiated [name]'s singleton [TaskCompute]).
     */
    private fun computeIfConstructed(name: String): TaskCompute<*>? {
        val registration = registrations[name] ?: return null
        registration.getComputeIfInitialized()?.let { return it }
        val visited = HashSet<String>().apply { add(name) }
        val queue = ArrayDeque<String>().apply { addLast(name) }
        while (queue.isNotEmpty()) {
            val current = queue.removeFirst()
            for (child in dependentsByTask[current].orEmpty()) {
                if (!visited.add(child)) continue
                if (registrations[child]?.getComputeIfInitialized() != null) {
                    return registration.getCompute()
                }
                queue.addLast(child)
            }
        }
        return null
    }

    private suspend fun executeBatch(key: String, runId: Long, session: RunSession) {
        val batch = tasksByTrigger[key].orEmpty()
        session.notifyTriggerStart(batch.map { it.name })
        if (batch.isEmpty()) return

        coroutineScope {
            batch.map { registration ->
                async {
                    executeEntry(registration = registration, runId = runId, session = session)
                }
            }.awaitAll()
        }
    }

    private suspend fun executeEntry(
        registration: TaskRegistration,
        runId: Long,
        session: RunSession,
    ) {
        val compute = registration.getCompute()
        try {
            val outcome = compute.invoke()
            if (outcome.executedInRunId != runId) {
                session.recordCachedIfAbsent(
                    name = registration.name,
                    dependencies = registration.dependencies,
                    failurePolicy = registration.failurePolicy,
                )
            }
        } catch (ce: CancellationException) {
            throw ce
        } catch (t: Throwable) {
            session.recordFailureIfAbsent(
                name = registration.name,
                dependencies = registration.dependencies,
                failurePolicy = registration.failurePolicy,
                error = t,
            )
            when (registration.failurePolicy) {
                FailurePolicy.FAIL_FAST -> throw t
                FailurePolicy.ISOLATE -> Unit
            }
        }
    }
}
