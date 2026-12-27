package com.github.asl.process

import android.os.IBinder
import android.os.Parcelable
import android.util.Log
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.ProcessState
import com.github.asl.parcel.process.SpawnedEmployee
import java.util.UUID
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeSource
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.cancel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/**
 * The Employee process tree. Supervisor creates, adopts, and stops Employees without knowing any
 * concrete domain: an Employee's children stop with it, a named top-level Employee that dies stays
 * as a DEAD record until it is stopped, and persistent Employee types are kept running.
 */
class EmployeeTree(
    private val employees: EmployeeManager,
    private val database: SupervisorDatabase,
    parentScope: CoroutineScope,
    private val factories: EmployeeFactoryRegistry,
    private val fgs: SupervisorFgsController = SupervisorFgsController(parentScope, 0, { true }),
) : AutoCloseable {
    private val store = employees.store
    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job) +
            Dispatchers.IO,
    )
    private val mutex = Mutex()
    private val slotGeneration = MutableStateFlow(0L)

    // Employees being stopped on request; their death removes the record instead of leaving one.
    private val reaping = mutableSetOf<EmployeeId>()
    private val keeping = mutableSetOf<EmployeeType>()
    private val singletonLocks = mutableMapOf<EmployeeType, Mutex>()
    private val restarts = mutableMapOf<EmployeeType, Duration>()
    private val started = mutableMapOf<EmployeeType, TimeSource.Monotonic.ValueTimeMark>()

    @Volatile private var closed = false

    init {
        employees.onDeath = ::died
    }

    /** Reconnects the Employees that survived a Supervisor restart and stops the others. */
    suspend fun recover() {
        for (row in store.purgeUnknownTypes()) {
            Log.w(
                TAG,
                "Purged persisted employee ${row.id.value} for uninstalled type ${row.type.value}",
            )
        }
        val claimed = mutableSetOf<EmployeeId>()
        for (record in store.all().filter { it.parent == null }) {
            when (record.state) {
                ProcessState.READY -> runCatching { adopt(record.launch, null, claimed) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.w(TAG, "Employee adoption failed: ${record.id.value}", error)
                    }

                ProcessState.DEAD -> if (record.name != null) claimed += record.id

                ProcessState.STARTING, ProcessState.STOPPING -> {}
            }
        }
        for (record in store.all()) {
            if (record.id !in claimed && store.get(record.id) != null) {
                val marked = record.state != ProcessState.DEAD
                if (marked) mutex.withLock { reaping += record.id }
                try {
                    employees.retireOrphan(record)
                } catch (error: Throwable) {
                    if (marked &&
                        store.get(record.id)?.let { it.state != ProcessState.DEAD } == true
                    ) {
                        withContext(NonCancellable) { mutex.withLock { reaping -= record.id } }
                    }
                    throw error
                }
            }
        }
        employees.pruneSlotHandoffs()
    }

    private suspend fun adopt(
        launch: EmployeeLaunch,
        expected: EmployeeRef?,
        claimed: MutableSet<EmployeeId>,
    ) {
        employees.connect(launch, true, expected)
        employees.callEmployee(launch.id) { employee ->
            employee.attachHost(hostEndpoint(launch.id))
        }
        employees.ready(launch.id)
        claimed += launch.id
        val children = employees.callEmployee(launch.id) { employee -> employee.children() }
        // A child that died, for example while Supervisor was gone, is retired as an orphan
        // without failing its parent.
        for (child in children) {
            runCatching {
                val record = checkNotNull(store.get(child.id)) { "Unknown child" }
                check(record.parent == launch.id && record.state == ProcessState.READY) {
                    "Child record is ${record.state} under ${record.parent?.value}"
                }
                adopt(child.launch, child, claimed)
            }.onFailure { error ->
                currentCoroutineContext().ensureActive()
                Log.w(TAG, "Child adoption failed: ${child.id.value}", error)
            }
        }
    }

    /** Starts the persistent Employee types that recovery did not adopt. */
    fun startPersistent() {
        for (type in factories.types()) {
            val policy = factories.get(type).launchPolicy as? EmployeeLaunchPolicy.Persistent<*>
                ?: continue
            scope.launch { keep(type, policy.arguments) }
        }
    }

    private suspend fun keep(type: EmployeeType, arguments: Parcelable) {
        val delay = mutex.withLock {
            if (!keeping.add(type)) return
            restarts[type]
        } ?: Duration.ZERO
        var retry = false
        try {
            delay(delay)
            if (!closed && preparePersistentSpawn(type) { retry = true }) {
                mutex.withLock { started[type] = TimeSource.Monotonic.markNow() }
                runCatching { spawn(EmployeeRequest(type, arguments, type.value), null) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.e(TAG, "Persistent employee ${type.value} failed to start", error)
                        restarted(type)
                        retry = true
                    }
            }
        } finally {
            withContext(NonCancellable) { mutex.withLock { keeping.remove(type) } }
        }
        if (retry && !closed) {
            scope.launch { keep(type, arguments) }
        }
    }

    private suspend fun preparePersistentSpawn(
        type: EmployeeType,
        scheduleRetry: () -> Unit,
    ): Boolean {
        val existing = store.named(type.value) ?: return true
        return when (existing.state) {
            ProcessState.READY, ProcessState.STARTING -> false

            ProcessState.DEAD -> {
                // A dead holder keeps the name reserved; releasing it lets the persistent
                // Employee start.
                store.retire(existing.id)
                true
            }

            ProcessState.STOPPING -> {
                val stopped = runCatching { stop(existing.id) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.e(
                            TAG,
                            "Waiting for stopping persistent employee ${type.value} failed",
                            error,
                        )
                        restarted(type)
                        scheduleRetry()
                    }
                    .isSuccess
                if (!stopped || closed) return false
                val remaining = store.named(type.value) ?: return true
                when (remaining.state) {
                    ProcessState.DEAD -> {
                        store.retire(remaining.id)
                        true
                    }

                    ProcessState.STOPPING -> {
                        restarted(type)
                        scheduleRetry()
                        false
                    }

                    ProcessState.READY, ProcessState.STARTING -> false
                }
            }
        }
    }

    /** Doubles the restart delay of an Employee type that died soon after starting. */
    private suspend fun restarted(type: EmployeeType) = mutex.withLock {
        val lived = started[type]?.elapsedNow() ?: Duration.ZERO
        val previous = restarts[type] ?: Duration.ZERO
        restarts[type] = if (lived >= STABLE) {
            FIRST_RESTART
        } else {
            (previous * 2).coerceIn(FIRST_RESTART, LAST_RESTART)
        }
    }

    suspend fun spawn(request: EmployeeRequest, parent: EmployeeId?): SpawnedEmployee {
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            request.type,
            request.arguments,
        )
        reserveWithPressure { employees.reserve(launch, parent, request.name) }
        var spawned: SpawnedEmployee? = null
        try {
            val connection = employees.connect(launch, initialHost = hostEndpoint(launch.id))
            employees.ready(launch.id)
            spawned = SpawnedEmployee(employees.reference(launch.id), connection.endpoint)
            return spawned
        } finally {
            if (spawned == null) {
                withContext(NonCancellable) { runCatching { stop(launch.id) }.onFailure {} }
            }
        }
    }

    suspend fun ensureSingleton(type: EmployeeType): SpawnedEmployee {
        val policy = checkNotNull(
            factories.get(type).launchPolicy as? EmployeeLaunchPolicy.SharedSingleton<*>,
        ) {
            "Employee type ${type.value} does not declare EmployeeLaunchPolicy.SharedSingleton"
        }
        val arguments = policy.arguments
        val lock = mutex.withLock { singletonLocks.getOrPut(type) { Mutex() } }
        return lock.withLock {
            val existing = store.named(type.value)
            if (existing != null) {
                if (existing.state == ProcessState.READY) {
                    val endpoint = employees.endpoint(existing.id)
                    if (endpoint != null) {
                        return@withLock SpawnedEmployee(
                            employees.reference(existing.id),
                            endpoint,
                        )
                    }
                }
                if (existing.state == ProcessState.DEAD) {
                    store.retire(existing.id)
                } else {
                    stop(existing.id)
                }
            }
            spawn(EmployeeRequest(type, arguments, type.value), null)
        }
    }

    suspend fun peekSingleton(type: EmployeeType): IBinder? {
        val existing = store.named(type.value) ?: return null
        if (existing.state != ProcessState.READY) return null
        return employees.endpoint(existing.id)
    }

    suspend fun find(name: String): NamedEmployee? {
        val record = store.named(name) ?: return null
        return NamedEmployee(info(record), record.launch, employees.endpoint(record.id))
    }

    suspend fun list(): List<EmployeeInfo> = store.all().map(::info)

    private fun info(record: EmployeeStore.Record) = EmployeeInfo(
        record.id,
        record.launch.type,
        record.name,
        record.parent,
        record.component,
        record.state,
        record.pid,
        record.uid,
        record.exitCode,
    )

    /** Stops an Employee and its descendants and waits for their deaths; a DEAD record goes too. */
    suspend fun stop(id: EmployeeId) {
        val record = store.get(id) ?: return
        val alive = record.state != ProcessState.DEAD
        if (alive) {
            mutex.withLock { reaping += id }
            // Mark STOPPING before stopping children so the parent cannot spawn new children
            // that escape this cascade.
            store.stopping(id)
        }
        // A dead Employee's children go too, in case its death is still being handled.
        val children = store.children(id)
        if (children.isNotEmpty()) {
            coroutineScope {
                children.map { child ->
                    async {
                        runCatching { stop(child.id) }.onFailure { error ->
                            currentCoroutineContext().ensureActive()
                            Log.w(
                                TAG,
                                "Stopping child ${child.id.value} of ${id.value} failed",
                                error,
                            )
                        }
                    }
                }.awaitAll()
            }
        }
        if (alive) {
            try {
                employees.stop(id)
                employees.awaitDeath(id)
            } catch (error: Throwable) {
                if (store.get(id)?.let { it.state != ProcessState.DEAD } == true) {
                    withContext(NonCancellable) { mutex.withLock { reaping -= id } }
                }
                throw error
            }
        } else {
            store.retire(id)
        }
    }

    private suspend fun died(id: EmployeeId) {
        slotGeneration.update { it + 1L }
        val record = store.get(id) ?: return
        val children = store.children(id)
        if (children.isNotEmpty()) {
            coroutineScope {
                children.map { child ->
                    async {
                        runCatching { stop(child.id) }.onFailure { error ->
                            currentCoroutineContext().ensureActive()
                            Log.w(
                                TAG,
                                "Stopping child ${child.id.value} of ${id.value} failed",
                                error,
                            )
                        }
                    }
                }.awaitAll()
            }
        }
        val requested = mutex.withLock { reaping.remove(id) }
        val persistentArgs = if (record.parent == null) {
            (
                factories.find(record.launch.type)?.launchPolicy
                    as? EmployeeLaunchPolicy.Persistent<*>
                )?.arguments
        } else {
            null
        }
        if (!requested && record.parent == null && record.name != null && persistentArgs == null) {
            store.killed(id, EmployeeInfo.KILLED_EXIT_CODE)
            return
        }
        store.retire(id)
        if (persistentArgs != null && !requested && !closed) {
            Log.w(TAG, "Persistent employee ${record.launch.type.value} died; restarting")
            restarted(record.launch.type)
            scope.launch { keep(record.launch.type, persistentArgs) }
        }
    }

    private suspend fun reserveWithPressure(action: suspend () -> Unit) {
        try {
            action()
            return
        } catch (exhausted: EmployeeStore.ComponentsExhausted) {
            val ready = store.readyIds()
            if (ready.isEmpty()) throw exhausted
            coroutineScope {
                ready.map { id ->
                    async {
                        runCatching {
                            employees.callEmployee(id) { employee -> employee.trim() }
                        }.onFailure { currentCoroutineContext().ensureActive() }
                    }
                }.awaitAll()
            }
        }
        withTimeout(COMPONENT_RELEASE_TIMEOUT) {
            var seen = slotGeneration.value
            while (true) {
                try {
                    action()
                    return@withTimeout
                } catch (_: EmployeeStore.ComponentsExhausted) {
                }
                seen = slotGeneration.first { it != seen }
            }
        }
    }

    private fun hostEndpoint(owner: EmployeeId): EmployeeHost =
        EmployeeHostBinder.asClient(EmployeeHostBinder.asBinder(Host(owner), scope))

    /** One per Employee; holding it is what lets that Employee manage its own children. */
    inner class Host(private val owner: EmployeeId) : EmployeeHost {
        override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
            this@EmployeeTree.spawn(request, owner)

        override suspend fun ensureSingleton(type: EmployeeType): SpawnedEmployee =
            this@EmployeeTree.ensureSingleton(type)

        override suspend fun peekSingleton(type: EmployeeType): IBinder? =
            this@EmployeeTree.peekSingleton(type)

        override suspend fun stop(child: EmployeeId) {
            val record = store.get(child) ?: return
            check(record.parent == owner) {
                "Employee ${child.value} is not a child of ${owner.value}"
            }
            this@EmployeeTree.stop(child)
        }

        override suspend fun exited(code: Int) {
            store.reportExit(owner, code)
        }

        override suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean =
            fgs.acquire(token, typeMask)

        override suspend fun releaseForegroundService(token: IBinder) {
            fgs.release(token)
        }
    }

    override fun close() {
        closed = true
        fgs.close()
        scope.cancel()
        database.close()
    }

    private companion object {
        const val TAG = "EmployeeTree"
        val COMPONENT_RELEASE_TIMEOUT = 20.seconds
        val FIRST_RESTART = 1.seconds
        val LAST_RESTART = 60.seconds
        val STABLE = 60.seconds
    }
}
