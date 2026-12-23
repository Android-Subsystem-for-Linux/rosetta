package com.github.asl.process

import android.os.IBinder
import android.os.Parcelable
import android.util.Log
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.ProcessState
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.RoleKey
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
 * The Employee process tree. Boss creates, adopts, and stops Employees without knowing any
 * role: an Employee's children stop with it, a named top-level Employee that dies stays as a DEAD
 * record until it is stopped, and the persistent roles are kept running.
 */
class EmployeeTree(
    private val employees: EmployeeManager,
    private val database: BossDatabase,
    parentScope: CoroutineScope,
    private val factories: RoleFactoryRegistry,
    private val fgs: BossFgsController = BossFgsController(parentScope, 0, { true }),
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
    private val keeping = mutableSetOf<RoleKey>()
    private val singletonLocks = mutableMapOf<RoleKey, Mutex>()
    private val restarts = mutableMapOf<RoleKey, Duration>()
    private val started = mutableMapOf<RoleKey, TimeSource.Monotonic.ValueTimeMark>()

    @Volatile private var closed = false

    init {
        employees.onDeath = ::died
    }

    /** Reconnects the Employees that survived a Boss restart and stops the others. */
    suspend fun recover() {
        for (row in store.purgeUnknownRoles()) {
            Log.w(
                TAG,
                "Purged persisted employee ${row.id.value} for uninstalled role ${row.role.value}",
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
                if (record.state != ProcessState.DEAD) mutex.withLock { reaping += record.id }
                employees.retireOrphan(record)
            }
        }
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
        // A child that died, for example while Boss was gone, is retired as an orphan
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

    /** Starts the persistent roles that recovery did not adopt. */
    fun startPersistent() {
        for (key in factories.keys()) {
            val policy = factories.get(key).launchPolicy as? RoleLaunchPolicy.Persistent<*>
                ?: continue
            scope.launch { keep(key, policy.arguments) }
        }
    }

    private suspend fun keep(role: RoleKey, arguments: Parcelable) {
        val delay = mutex.withLock {
            if (!keeping.add(role)) return
            restarts[role]
        } ?: Duration.ZERO
        var retry = false
        try {
            delay(delay)
            if (!closed && preparePersistentSpawn(role) { retry = true }) {
                mutex.withLock { started[role] = TimeSource.Monotonic.markNow() }
                runCatching { spawn(EmployeeRequest(role, arguments, role.value), null) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.e(TAG, "Persistent role ${role.value} failed to start", error)
                        restarted(role)
                        retry = true
                    }
            }
        } finally {
            withContext(NonCancellable) { mutex.withLock { keeping.remove(role) } }
        }
        if (retry && !closed) {
            scope.launch { keep(role, arguments) }
        }
    }

    private suspend fun preparePersistentSpawn(
        role: RoleKey,
        scheduleRetry: () -> Unit,
    ): Boolean {
        val existing = store.named(role.value) ?: return true
        return when (existing.state) {
            ProcessState.READY, ProcessState.STARTING -> false

            ProcessState.DEAD -> {
                // A dead holder keeps the name reserved; releasing it lets the persistent
                // role start.
                store.retire(existing.id)
                true
            }

            ProcessState.STOPPING -> {
                val stopped = runCatching { stop(existing.id) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.e(
                            TAG,
                            "Waiting for stopping persistent role ${role.value} failed",
                            error,
                        )
                        restarted(role)
                        scheduleRetry()
                    }
                    .isSuccess
                if (!stopped || closed) return false
                val remaining = store.named(role.value) ?: return true
                when (remaining.state) {
                    ProcessState.DEAD -> {
                        store.retire(remaining.id)
                        true
                    }

                    ProcessState.STOPPING -> {
                        restarted(role)
                        scheduleRetry()
                        false
                    }

                    ProcessState.READY, ProcessState.STARTING -> false
                }
            }
        }
    }

    /** Doubles the restart delay of a role that died soon after starting. */
    private suspend fun restarted(role: RoleKey) = mutex.withLock {
        val lived = started[role]?.elapsedNow() ?: Duration.ZERO
        val previous = restarts[role] ?: Duration.ZERO
        restarts[role] = if (lived >= STABLE) {
            FIRST_RESTART
        } else {
            (previous * 2).coerceIn(FIRST_RESTART, LAST_RESTART)
        }
    }

    suspend fun spawn(request: EmployeeRequest, parent: EmployeeId?): SpawnedEmployee {
        val launch = EmployeeLaunch(
            EmployeeId(UUID.randomUUID().toString()),
            request.role,
            request.arguments,
        )
        reserveWithPressure { employees.reserve(launch, parent, request.name) }
        var spawned: SpawnedEmployee? = null
        try {
            val connection = employees.connect(launch)
            employees.callEmployee(launch.id) { employee ->
                employee.attachHost(hostEndpoint(launch.id))
            }
            employees.ready(launch.id)
            spawned = SpawnedEmployee(employees.reference(launch.id), connection.roleEndpoint)
            return spawned
        } finally {
            if (spawned == null) {
                withContext(NonCancellable) { runCatching { stop(launch.id) }.onFailure {} }
            }
        }
    }

    suspend fun ensureSingleton(role: RoleKey): SpawnedEmployee {
        val policy = checkNotNull(
            factories.get(role).launchPolicy as? RoleLaunchPolicy.SharedSingleton<*>,
        ) {
            "Role ${role.value} does not declare RoleLaunchPolicy.SharedSingleton"
        }
        val arguments = policy.arguments
        val lock = mutex.withLock { singletonLocks.getOrPut(role) { Mutex() } }
        return lock.withLock {
            val existing = store.named(role.value)
            if (existing != null) {
                if (existing.state == ProcessState.READY) {
                    val endpoint = employees.roleEndpoint(existing.id)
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
            spawn(EmployeeRequest(role, arguments, role.value), null)
        }
    }

    suspend fun peekSingleton(role: RoleKey): IBinder? {
        val existing = store.named(role.value) ?: return null
        if (existing.state != ProcessState.READY) return null
        return employees.roleEndpoint(existing.id)
    }

    suspend fun find(name: String): NamedEmployee? {
        val record = store.named(name) ?: return null
        return NamedEmployee(info(record), record.launch, employees.roleEndpoint(record.id))
    }

    suspend fun list(): List<EmployeeInfo> = store.all().map(::info)

    private fun info(record: EmployeeStore.Record) = EmployeeInfo(
        record.id,
        record.launch.role,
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
            employees.stop(id)
            employees.awaitDeath(id)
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
            (factories.find(record.launch.role)?.launchPolicy as? RoleLaunchPolicy.Persistent<*>)
                ?.arguments
        } else {
            null
        }
        if (!requested && record.parent == null && record.name != null && persistentArgs == null) {
            store.killed(id, EmployeeInfo.KILLED_EXIT_CODE)
            return
        }
        store.retire(id)
        if (persistentArgs != null && !requested && !closed) {
            Log.w(TAG, "Persistent role ${record.launch.role.value} died; restarting")
            restarted(record.launch.role)
            scope.launch { keep(record.launch.role, persistentArgs) }
        }
    }

    private suspend fun reserveWithPressure(action: suspend () -> Unit) {
        try {
            action()
            return
        } catch (_: EmployeeStore.ComponentsExhausted) {}
        val ready = store.readyIds()
        coroutineScope {
            ready.map { id ->
                async {
                    runCatching {
                        employees.callEmployee(id) { employee -> employee.trim() }
                    }.onFailure { currentCoroutineContext().ensureActive() }
                }
            }.awaitAll()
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

        override suspend fun ensureSingleton(role: RoleKey): SpawnedEmployee =
            this@EmployeeTree.ensureSingleton(role)

        override suspend fun peekSingleton(role: RoleKey): IBinder? =
            this@EmployeeTree.peekSingleton(role)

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
