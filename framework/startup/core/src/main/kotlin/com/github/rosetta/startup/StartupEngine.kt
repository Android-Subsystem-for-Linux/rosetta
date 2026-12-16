package com.github.rosetta.startup

import android.os.Looper
import androidx.annotation.MainThread
import com.github.rosetta.startup.coroutines.MainDispatcherInterceptor
import com.github.rosetta.startup.coroutines.RootContext
import com.github.rosetta.startup.process.ProcessMatcher
import com.github.rosetta.startup.task.TaskCompute
import com.github.rosetta.startup.task.TaskRegistration
import java.util.concurrent.atomic.AtomicLong
import kotlin.coroutines.ContinuationInterceptor
import kotlin.time.Duration.Companion.nanoseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext

/**
 * Core DI-agnostic startup orchestration engine.
 *
 * Manages multi-process filtering, synchronous blocking triggers with main-thread anti-deadlock
 * interception ([triggerBlocking]), asynchronous suspending triggers ([trigger] / [triggerAsync]),
 * on-demand task awaiting ([awaitTask]), transitive cache invalidation ([invalidate]), and full
 * execution telemetry ([StartupStats]).
 */
class StartupEngine(
    private val registrations: Map<String, TaskRegistration>,
    val currentProcess: String,
    val packageName: String,
    private val listeners: Set<StartupListener> = emptySet(),
    private val mainThreadChecker: () -> Boolean = DEFAULT_MAIN_THREAD_CHECKER,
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
     * Synchronously executes all tasks registered for [key] (eligible in [currentProcess]) on the
     * main thread, installing [MainDispatcherInterceptor] to prevent `runBlocking` + `Main`
     * deadlocks.
     */
    @MainThread
    fun triggerBlocking(key: String = Triggers.STARTUP): StartupStats {
        require(mainThreadChecker()) {
            "triggerBlocking('$key') must be called on the main thread, was " +
                "'${Thread.currentThread().name}'"
        }
        return executeTrigger(key) { runId, session, rootContext ->
            runBlocking(context = rootContext) {
                val eventLoopDispatcher = checkNotNull(
                    coroutineContext[ContinuationInterceptor] as? CoroutineDispatcher,
                ) {
                    "Blocking event loop CoroutineDispatcher missing from runBlocking context"
                }
                val interceptor = MainDispatcherInterceptor(
                    mainEventLoopDispatcher = eventLoopDispatcher,
                    isMainThread = mainThreadChecker,
                )
                withContext(interceptor + interceptor.main.immediate) {
                    executeBatch(key = key, runId = runId, session = session)
                }
            }
        }
    }

    /**
     * Non-blocking suspending trigger sharing the singleton [com.github.rosetta.startup.task.TaskCompute]
     * cache with [triggerBlocking] and [awaitTask].
     */
    suspend fun trigger(key: String = Triggers.STARTUP): StartupStats =
        executeTrigger(key) { runId, session, rootContext ->
            withContext(rootContext) {
                executeBatch(key = key, runId = runId, session = session)
            }
        }

    private inline fun executeTrigger(
        key: String,
        body: (runId: Long, session: RunSession, rootContext: RootContext) -> Unit,
    ): StartupStats {
        val runId = runIdGenerator.incrementAndGet()
        val startNanos = System.nanoTime()
        val session = RunSession(
            trigger = key,
            triggerStartNanos = startNanos,
            listeners = listeners,
        )
        val rootContext = RootContext(trigger = key, runId = runId, session = session)
        body(runId, session, rootContext)
        val totalNanos = (System.nanoTime() - startNanos).coerceAtLeast(0L)
        return StartupStats(
            trigger = key,
            processName = currentProcess,
            totalDuration = totalNanos.nanoseconds,
            tasks = session.snapshotRecords(),
        ).also(session::notifyTriggerComplete)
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

    /** Returns the names of tasks eligible for [key] in [currentProcess]. */
    fun tasksForTrigger(key: String): List<String> = tasksByTrigger[key]?.map { it.name }.orEmpty()

    /** Returns all task names registered in this engine across all triggers and processes. */
    fun allRegisteredTasks(): Set<String> = registrations.keys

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

    companion object {
        private val DEFAULT_MAIN_THREAD_CHECKER: () -> Boolean = {
            Looper.myLooper() === Looper.getMainLooper()
        }
    }
}
