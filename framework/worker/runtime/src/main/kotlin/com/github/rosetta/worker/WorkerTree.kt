package com.github.rosetta.worker

import android.content.Context
import android.os.Parcelable
import android.util.Log
import com.github.rosetta.worker.parcel.AssetFileResult
import com.github.rosetta.worker.parcel.NamedWorker
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.RoleKey
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerLaunch
import com.github.rosetta.worker.parcel.WorkerRef
import com.github.rosetta.worker.parcel.WorkerRequest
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
 * The Worker process tree. Supervisor creates, adopts, and stops Workers without knowing any
 * role: a Worker's children stop with it, a named top-level Worker that dies stays as a DEAD
 * record until it is stopped, and the persistent roles are kept running.
 */
class WorkerTree(
    context: Context,
    private val workers: WorkerManager,
    private val database: SupervisorDatabase,
    parentScope: CoroutineScope,
    private val factories: RoleFactoryRegistry,
) : AutoCloseable {
    private val store = workers.store
    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job) +
            Dispatchers.IO,
    )
    private val assets = SupervisorAssetFiles(context, scope)
    private val mutex = Mutex()
    private val slotGeneration = MutableStateFlow(0L)

    // Workers being stopped on request; their death removes the record instead of leaving one.
    private val reaping = mutableSetOf<WorkerId>()
    private val keeping = mutableSetOf<RoleKey>()
    private val restarts = mutableMapOf<RoleKey, Duration>()
    private val started = mutableMapOf<RoleKey, TimeSource.Monotonic.ValueTimeMark>()

    @Volatile private var closed = false

    init {
        workers.onDeath = ::died
    }

    /** Reconnects the Workers that survived a Supervisor restart and stops the others. */
    suspend fun recover() {
        val claimed = mutableSetOf<WorkerId>()
        for (record in store.all().filter { it.parent == null }) {
            when (record.state) {
                ProcessState.READY -> runCatching { adopt(record.launch, null, claimed) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.w(TAG, "Worker adoption failed: ${record.id.value}", error)
                    }

                ProcessState.DEAD -> if (record.name != null) claimed += record.id

                ProcessState.STARTING, ProcessState.STOPPING -> {}
            }
        }
        for (record in store.all()) {
            if (record.id !in claimed && store.get(record.id) != null) {
                if (record.state != ProcessState.DEAD) mutex.withLock { reaping += record.id }
                workers.retireOrphan(record)
            }
        }
    }

    private suspend fun adopt(
        launch: WorkerLaunch,
        expected: WorkerRef?,
        claimed: MutableSet<WorkerId>,
    ) {
        workers.connect(launch, true, expected)
        workers.callWorker(launch.id) { worker -> worker.attachHost(hostEndpoint(launch.id)) }
        workers.ready(launch.id)
        claimed += launch.id
        val children = workers.callWorker(launch.id) { worker -> worker.children() }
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

    /** Starts the persistent roles that recovery did not adopt. */
    fun startPersistent() {
        for (key in factories.keys()) {
            val arguments = factories.get(key).persistentArguments ?: continue
            scope.launch { keep(key, arguments) }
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
            if (closed) return
            val existing = store.named(role.value)
            if (existing != null) {
                if (existing.state != ProcessState.DEAD) return
                // A dead holder keeps the name reserved; releasing it lets the persistent role start.
                store.retire(existing.id)
            }
            mutex.withLock { started[role] = TimeSource.Monotonic.markNow() }
            runCatching { spawn(WorkerRequest(role, arguments, role.value), null) }
                .onFailure { error ->
                    currentCoroutineContext().ensureActive()
                    Log.e(TAG, "Persistent role ${role.value} failed to start", error)
                    restarted(role)
                    retry = true
                }
        } finally {
            mutex.withLock { keeping.remove(role) }
            if (retry && !closed) {
                scope.launch { keep(role, arguments) }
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

    suspend fun spawn(request: WorkerRequest, parent: WorkerId?): SpawnedWorker {
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            request.role,
            request.arguments,
        )
        reserveWithPressure { workers.reserve(launch, parent, request.name) }
        var spawned: SpawnedWorker? = null
        try {
            val connection = workers.connect(launch)
            workers.callWorker(launch.id) { worker -> worker.attachHost(hostEndpoint(launch.id)) }
            workers.ready(launch.id)
            spawned = SpawnedWorker(workers.reference(launch.id), connection.roleEndpoint)
            return spawned
        } finally {
            if (spawned == null) {
                withContext(NonCancellable) { runCatching { stop(launch.id) }.onFailure {} }
            }
        }
    }

    suspend fun find(name: String): NamedWorker? {
        val record = store.named(name) ?: return null
        return NamedWorker(info(record), record.launch, workers.roleEndpoint(record.id))
    }

    suspend fun list(): List<WorkerInfo> = store.all().map(::info)

    private fun info(record: WorkerStore.Record) = WorkerInfo(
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

    /** Stops a Worker and its descendants and waits for their deaths; a DEAD record goes too. */
    suspend fun stop(id: WorkerId) {
        val record = store.get(id) ?: return
        val alive = record.state != ProcessState.DEAD
        if (alive) {
            mutex.withLock { reaping += id }
            // Mark STOPPING before stopping children so the parent cannot spawn new children
            // that escape this cascade.
            store.stopping(id)
        }
        // A dead Worker's children go too, in case its death is still being handled.
        val children = store.children(id)
        if (children.isNotEmpty()) {
            coroutineScope {
                children.map { child -> async { stop(child.id) } }.awaitAll()
            }
        }
        if (alive) {
            workers.stop(id)
            workers.awaitDeath(id)
        } else {
            store.retire(id)
        }
    }

    private suspend fun died(id: WorkerId) {
        slotGeneration.update { it + 1L }
        val record = store.get(id) ?: return
        val children = store.children(id)
        if (children.isNotEmpty()) {
            coroutineScope {
                children.map { child -> async { stop(child.id) } }.awaitAll()
            }
        }
        val requested = mutex.withLock { reaping.remove(id) }
        val persistentArgs = if (record.parent == null) {
            factories.get(record.launch.role).persistentArguments
        } else {
            null
        }
        if (!requested && record.parent == null && record.name != null && persistentArgs == null) {
            store.killed(id, WorkerInfo.KILLED_EXIT_CODE)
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
        } catch (_: WorkerStore.ComponentsExhausted) {}
        val ready = store.readyIds()
        coroutineScope {
            ready.map { id ->
                async {
                    runCatching {
                        workers.callWorker(id) { worker -> worker.trim() }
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
                } catch (_: WorkerStore.ComponentsExhausted) {
                }
                seen = slotGeneration.first { it != seen }
            }
        }
    }

    private fun hostEndpoint(owner: WorkerId): WorkerHost =
        WorkerHostBinder.asClient(WorkerHostBinder.asBinder(Host(owner), scope))

    /** One per Worker; holding it is what lets that Worker manage its own children. */
    inner class Host(private val owner: WorkerId) : WorkerHost {
        override suspend fun spawn(request: WorkerRequest): SpawnedWorker =
            this@WorkerTree.spawn(request, owner)

        override suspend fun stop(child: WorkerId) {
            val record = store.get(child) ?: return
            check(record.parent == owner) {
                "Worker ${child.value} is not a child of ${owner.value}"
            }
            this@WorkerTree.stop(child)
        }

        override suspend fun exited(code: Int) {
            store.reportExit(owner, code)
        }

        override suspend fun openAssetFd(name: String): AssetFileResult = assets.open(name)
    }

    override fun close() {
        closed = true
        scope.cancel()
        assets.close()
        database.close()
    }

    private companion object {
        const val TAG = "WorkerTree"
        val COMPONENT_RELEASE_TIMEOUT = 20.seconds
        val FIRST_RESTART = 1.seconds
        val LAST_RESTART = 60.seconds
        val STABLE = 60.seconds
    }
}
