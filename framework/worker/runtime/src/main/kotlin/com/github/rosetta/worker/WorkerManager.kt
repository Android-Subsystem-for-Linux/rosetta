package com.github.rosetta.worker

import android.content.Context
import android.content.Intent
import android.os.IBinder
import android.os.Process
import com.github.rosetta.worker.parcel.ProcessState
import com.github.rosetta.worker.parcel.WorkerConnection
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerLaunch
import com.github.rosetta.worker.parcel.WorkerRef
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Common lifecycle only. Role business and database details stay outside this class. */
class WorkerManager(
    private val context: Context,
    internal val store: WorkerStore,
    private val scope: CoroutineScope,
) {
    // Preserves the public 4-argument constructor signature for external callers and tests.
    constructor(
        context: Context,
        store: WorkerStore,
        scope: CoroutineScope,
        @Suppress("UNUSED_PARAMETER") factories: RoleFactoryRegistry,
    ) : this(context, store, scope)

    private class Connection(
        val launch: WorkerLaunch,
        val component: String,
        val binding: ServiceBinding,
        scope: CoroutineScope,
        connect: suspend () -> WorkerConnection,
    ) {
        private val job = SupervisorJob(scope.coroutineContext.job)
        val ready: Deferred<WorkerConnection> =
            CoroutineScope(scope.coroutineContext + job).async(start = CoroutineStart.LAZY) {
                try {
                    connect()
                } catch (error: Throwable) {
                    binding.stop()
                    throw error
                }
            }.also { deferred ->
                deferred.invokeOnCompletion { job.complete() }
            }

        suspend fun close() {
            if (!ready.isCompleted || ready.isCancelled) binding.stop()
            ready.cancel()
            binding.close()
            ready.join()
            job.cancel()
        }
    }

    private val mutex = Mutex()
    private val connections = mutableMapOf<WorkerId, Connection>()
    private val components = (0 until WorkerServiceGroup.Count).map {
        WorkerServiceGroup.of(it).name
    }

    @Volatile
    private var closed = false

    /** Runs after a Worker's death is recorded; it decides when the DEAD record is retired. */
    var onDeath: suspend (WorkerId) -> Unit = {}

    suspend fun reserve(launch: WorkerLaunch, parent: WorkerId?, name: String?): String {
        check(!closed)
        return store.reserve(launch, components, parent, name)
    }

    suspend fun connect(
        launch: WorkerLaunch,
        recovering: Boolean = false,
        expected: WorkerRef? = null,
    ): WorkerConnection {
        val record = requireNotNull(store.get(launch.id))
        check(record.launch == launch && record.state != ProcessState.DEAD)
        val name = requireNotNull(record.component)
        check(name in components)
        val binding = ServiceBinding(
            context,
            Intent().setClassName(context, name).putExtra(EXTRA_LAUNCH, launch),
            Context.BIND_IMPORTANT or if (recovering) 0 else Context.BIND_AUTO_CREATE,
            launch.id,
            { departed(launch.id, name) },
            scope,
        )
        val candidate = Connection(launch, name, binding, scope) {
            connectOriginal(binding, record, expected)
        }
        var retained = false
        val selected = try {
            mutex.withLock {
                check(!closed)
                connections.getOrPut(launch.id) { candidate }
            }.also { retained = it === candidate }
        } finally {
            if (!retained) candidate.close()
        }
        if (retained) selected.ready.start()
        return selected.ready.await()
    }

    private suspend fun connectOriginal(
        binding: ServiceBinding,
        record: WorkerStore.Record,
        expected: WorkerRef?,
    ): WorkerConnection {
        val remote = binding.connect()
        expected?.let {
            check(it.launch == record.launch && it.component == record.component)
            check(it.binder == remote.asBinder()) { "Replacement cannot be adopted" }
        }
        val value = binding.call { remote.connect() }
        val description = value.description
        check(
            description.launch == record.launch && description.pid > 0 &&
                description.uid == Process.myUid() &&
                description.instanceToken.isNotEmpty(),
        )
        record.instanceToken?.let {
            check(
                it == description.instanceToken && record.pid == description.pid &&
                    record.uid == description.uid,
            ) { "Worker process birth changed" }
        }
        if (record.state != ProcessState.STOPPING) store.describe(description)
        binding.retain()
        return value
    }

    suspend fun reference(id: WorkerId): WorkerRef {
        val connection = requireNotNull(mutex.withLock { connections[id] })
        val value = connection.ready.await()
        return WorkerRef(
            connection.launch,
            connection.component,
            value.description.instanceToken,
            requireNotNull(connection.binding.endpoint),
        )
    }

    suspend fun ready(id: WorkerId) {
        val connection = requireNotNull(mutex.withLock { connections[id] })
        store.ready(id, connection.component)
    }

    suspend fun adopt(value: WorkerRef) {
        connect(value.launch, true, value)
        ready(value.id)
    }

    /** Calls the Worker's management interface, which every role shares. */
    suspend fun <Result> callWorker(id: WorkerId, action: suspend (IWorker) -> Result): Result {
        val connection = requireNotNull(mutex.withLock { connections[id] })
        connection.ready.await()
        val remote = requireNotNull(connection.binding.endpoint)
        return connection.binding.call { action(remote) }
    }

    /** The role endpoint of a connected Worker, or null. */
    suspend fun roleEndpoint(id: WorkerId): IBinder? {
        val connection = mutex.withLock { connections[id] } ?: return null
        if (!connection.ready.isCompleted || connection.ready.isCancelled) return null
        return connection.ready.await().roleEndpoint
    }

    suspend fun stop(id: WorkerId) {
        val row = store.get(id) ?: return
        if (row.state == ProcessState.DEAD) return
        store.stopping(id)
        if (mutex.withLock { connections[id] } == null) {
            runCatching { connect(row.launch, true) }
                .onFailure { currentCoroutineContext().ensureActive() }
        }
        mutex.withLock { connections[id] }?.binding?.stop()
    }

    suspend fun awaitDeath(id: WorkerId) {
        val binding = mutex.withLock { connections[id]?.binding }
        if (binding != null) {
            binding.awaitDeath()
        } else {
            check(store.get(id)?.state.let { it == null || it == ProcessState.DEAD }) {
                "Worker death has not been established"
            }
        }
    }

    suspend fun retireOrphan(record: WorkerStore.Record) {
        if (record.state == ProcessState.DEAD) {
            store.retire(record.id)
        } else {
            stop(record.id)
            awaitDeath(record.id)
        }
    }

    private suspend fun departed(id: WorkerId, component: String) {
        if (closed || !store.dead(id, component)) return
        try {
            onDeath(id)
        } finally {
            mutex.withLock { connections.remove(id) }
        }
    }

    suspend fun close() {
        val owned = mutex.withLock {
            closed = true
            connections.values.toList().also { connections.clear() }
        }
        owned.forEach { it.close() }
    }

    companion object {
        const val EXTRA_LAUNCH = "rosetta.worker.launch"
    }
}
