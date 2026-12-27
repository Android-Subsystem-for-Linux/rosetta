package com.github.asl.process

import android.content.Context
import android.os.IBinder
import android.os.Process
import com.github.asl.binder.BinderRpc
import com.github.asl.parcel.process.EmployeeConnection
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.parcel.process.ProcessState
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** Common lifecycle only. Employee business logic and database details stay outside this class. */
class EmployeeManager(
    private val context: Context,
    internal val store: EmployeeStore,
    private val scope: CoroutineScope,
    private val handoff: EmployeeSlotHandoff = EmployeeSlotHandoff.forContext(context),
) {
    private class Connection(
        val launch: EmployeeLaunch,
        val component: String,
        val binding: ServiceBinding,
        scope: CoroutineScope,
        connect: suspend () -> EmployeeConnection,
    ) {
        private val job = SupervisorJob(scope.coroutineContext.job)
        val ready: Deferred<EmployeeConnection> =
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
    private val connections = mutableMapOf<EmployeeId, Connection>()
    private val components = EmployeeSlots.allComponents()

    @Volatile
    private var closed = false

    /** Runs after an Employee's death is recorded; it decides when the DEAD record is retired. */
    var onDeath: suspend (EmployeeId) -> Unit = {}

    suspend fun reserve(launch: EmployeeLaunch, parent: EmployeeId?, name: String?): String {
        check(!closed)
        return store.reserve(launch, components, parent, name)
    }

    suspend fun connect(
        launch: EmployeeLaunch,
        recovering: Boolean = false,
        expected: EmployeeRef? = null,
        initialHost: EmployeeHost? = null,
    ): EmployeeConnection {
        check(!closed)
        val record = requireNotNull(store.get(launch.id))
        check(record.launch == launch && record.state != ProcessState.DEAD)
        val name = requireNotNull(record.component)
        val slotIndex = if (!recovering) {
            requireNotNull(EmployeeSlots.parseSlotIndex(name)) {
                "Invalid employee slot component: $name"
            }
        } else {
            null
        }
        val binding = ServiceBinding(
            context,
            EmployeeSlots.bindIntent(context, name, launch.id),
            Context.BIND_IMPORTANT or Context.BIND_INCLUDE_CAPABILITIES or
                if (recovering) 0 else Context.BIND_AUTO_CREATE,
            launch.id,
            { departed(launch.id, name) },
            scope,
        )
        val candidate = Connection(launch, name, binding, scope) {
            connectOriginal(binding, record, expected, initialHost)
        }
        var retained = false
        val selected = try {
            mutex.withLock {
                check(!closed)
                connections.getOrPut(launch.id) { candidate }
            }.also { retained = it === candidate }
        } finally {
            if (!retained) withContext(NonCancellable) { candidate.close() }
        }
        if (retained) {
            // Write handoff only after winning the connection map entry and before bindService.
            if (slotIndex != null) {
                handoff.write(slotIndex, record.id, record.launch.type, record.argumentsJson)
            }
            selected.ready.start()
        }
        return selected.ready.await()
    }

    private suspend fun connectOriginal(
        binding: ServiceBinding,
        record: EmployeeStore.Record,
        expected: EmployeeRef?,
        initialHost: EmployeeHost?,
    ): EmployeeConnection {
        val remote = binding.connect()
        expected?.let {
            check(it.launch == record.launch && it.component == record.component)
            check(it.binder == BinderRpc.binderOf(remote)) { "Replacement cannot be adopted" }
        }
        val value = if (initialHost != null) {
            // Deliver initialHost concurrently with connect() so early acquireForegroundService()
            // calls inside onStartEmployee() complete instead of deadlocking for 30s.
            coroutineScope {
                val attach = async { binding.call { remote.attachHost(initialHost) } }
                try {
                    val connected = binding.call { remote.connect() }
                    attach.await()
                    connected
                } catch (error: Throwable) {
                    attach.cancel()
                    throw error
                }
            }
        } else {
            binding.call { remote.connect() }
        }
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
            ) { "Employee process birth changed" }
        }
        if (record.state != ProcessState.STOPPING) store.describe(description)
        binding.retain()
        return value
    }

    suspend fun reference(id: EmployeeId): EmployeeRef {
        val connection = requireNotNull(mutex.withLock { connections[id] })
        val value = connection.ready.await()
        return EmployeeRef(
            connection.launch,
            connection.component,
            value.description.instanceToken,
            BinderRpc.binderOf(requireNotNull(connection.binding.endpoint)),
        )
    }

    suspend fun ready(id: EmployeeId) {
        val connection = requireNotNull(mutex.withLock { connections[id] })
        store.ready(id, connection.component)
    }

    /** Calls the Employee's management interface, which every Employee service shares. */
    suspend fun <Result> callEmployee(
        id: EmployeeId,
        action: suspend (EmployeeControl) -> Result,
    ): Result {
        val connection = requireNotNull(mutex.withLock { connections[id] })
        connection.ready.await()
        val remote = requireNotNull(connection.binding.endpoint)
        return connection.binding.call { action(remote) }
    }

    /** The business endpoint of a connected, alive Employee, or null. */
    suspend fun endpoint(id: EmployeeId): IBinder? {
        val connection = mutex.withLock { connections[id] } ?: return null
        if (!connection.ready.isCompleted || connection.ready.isCancelled) return null
        val binder = try {
            connection.ready.await().endpoint
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (_: Throwable) {
            return null
        }
        return binder.takeIf { it.isBinderAlive }
    }

    suspend fun stop(id: EmployeeId) {
        val row = store.get(id) ?: return
        if (row.state == ProcessState.DEAD) return
        store.stopping(id)
        if (mutex.withLock { connections[id] } == null) {
            runCatching { connect(row.launch, true) }
                .onFailure { currentCoroutineContext().ensureActive() }
        }
        mutex.withLock { connections[id] }?.binding?.stop()
    }

    suspend fun awaitDeath(id: EmployeeId) {
        val binding = mutex.withLock { connections[id]?.binding }
        if (binding != null) {
            binding.awaitDeath()
        } else {
            check(store.get(id)?.state.let { it == null || it == ProcessState.DEAD }) {
                "Employee death has not been established"
            }
        }
    }

    suspend fun retireOrphan(record: EmployeeStore.Record) {
        if (record.state == ProcessState.DEAD) {
            store.retire(record.id)
        } else {
            stop(record.id)
            awaitDeath(record.id)
        }
    }

    /** Removes stale handoff files and leftover `.tmp` entries not owned by any live DB record. */
    suspend fun pruneSlotHandoffs() {
        val occupied = store.all()
            .mapNotNull { it.component?.let(EmployeeSlots::parseSlotIndex) }
            .toSet()
        handoff.prune(occupied)
    }

    private suspend fun departed(id: EmployeeId, component: String) {
        if (closed) return
        // Delete handoff before releasing UNIQUE(component) in supervisor.db to eliminate TOCTOU
        // races with a concurrent spawn reusing the same slot.
        EmployeeSlots.parseSlotIndex(component)?.let { slotIndex ->
            handoff.delete(slotIndex, expectedId = id)
        }
        if (!store.dead(id, component)) return
        try {
            onDeath(id)
        } finally {
            withContext(NonCancellable) { mutex.withLock { connections.remove(id) } }
        }
    }

    suspend fun close() {
        val owned = mutex.withLock {
            closed = true
            connections.values.toList().also { connections.clear() }
        }
        owned.forEach { it.close() }
    }
}
