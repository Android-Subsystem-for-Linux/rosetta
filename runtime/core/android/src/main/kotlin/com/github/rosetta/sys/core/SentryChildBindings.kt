package com.github.rosetta.sys.core

import android.content.Context
import android.content.Intent
import android.util.Log
import com.github.rosetta.binder.BinderRpc
import com.github.rosetta.worker.ServiceBinding
import com.github.rosetta.worker.WorkerManager
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRef
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** The sentry holds its executor address spaces and optional auxiliary child workers (e.g. display). */
class SentryChildBindings(private val context: Context, parentScope: CoroutineScope) {
    private class BoundChild(val worker: WorkerRef, val connection: ServiceBinding)

    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val mutex = Mutex()
    private val executors = mutableMapOf<WorkerId, BoundChild>()
    private val auxiliary = mutableMapOf<WorkerId, BoundChild>()
    private var closed = false

    suspend fun retainExecutor(worker: WorkerRef) = retain(executors, worker)

    /** Retains a non-executor child Worker (such as DisplayRole) until Sentry closes or it dies. */
    suspend fun retainAuxiliary(worker: WorkerRef) = retain(auxiliary, worker)

    private suspend fun retain(target: MutableMap<WorkerId, BoundChild>, worker: WorkerRef) {
        val intent = Intent().setClassName(context, worker.component)
            .putExtra(WorkerManager.EXTRA_LAUNCH, worker.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            worker.id,
            { dead ->
                mutex.withLock {
                    if (target[worker.id]?.connection === dead) target.remove(worker.id) else null
                }?.connection?.close()
            },
            scope,
        )
        val candidate = BoundChild(worker, binding)
        val child = mutex.withLock {
            check(!closed)
            target.getOrPut(worker.id) { candidate }
        }
        if (child !== candidate) {
            binding.close()
            check(child.worker.binder == worker.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(BinderRpc.binderOf(binding.connect()) == worker.binder)
            mutex.withLock {
                check(!closed && target[worker.id] === child && worker.binder.isBinderAlive)
            }
            retained = true
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    mutex.withLock { if (target[worker.id] === child) target.remove(worker.id) }
                    binding.close()
                }
            }
        }
    }

    /** The live children other than retiring executors, for adoption by a new Supervisor. */
    suspend fun adoptable(retiring: Set<String>): List<WorkerRef> = mutex.withLock {
        val liveExecutors = executors.values
            .filter { it.worker.binder.isBinderAlive && it.worker.id.value !in retiring }
            .map { it.worker }
        val liveAuxiliary = auxiliary.values
            .filter { it.worker.binder.isBinderAlive }
            .map { it.worker }
        liveExecutors + liveAuxiliary
    }

    suspend fun awaitExecutorDeath(worker: WorkerRef) {
        val child = mutex.withLock { executors[worker.id] }
        if (child == null) {
            check(!worker.binder.isBinderAlive) { "Executor death has not been established" }
            return
        }
        check(child.worker.binder == worker.binder) { "Executor birth changed" }
        // The death callback owns removal/unbinding. Keep importance and the
        // original death observer until the process has actually exited.
        child.connection.awaitDeath()
    }

    suspend fun close() {
        val bindings = mutex.withLock {
            closed = true
            executors.values.map { it.connection } + auxiliary.values.map { it.connection }
        }
        try {
            bindings.forEach { binding ->
                runCatching { binding.stop() }
                    .onFailure { error -> Log.w(TAG, "Failed to stop child binding", error) }
            }
            bindings.forEach { binding ->
                runCatching { binding.awaitDeath() }
                    .onFailure { error ->
                        if (error is CancellationException) {
                            currentCoroutineContext().ensureActive()
                        }
                        Log.w(TAG, "Timed out waiting for child binding death", error)
                    }
            }
        } finally {
            withContext(NonCancellable) {
                scope.coroutineContext.job.cancelAndJoin()
            }
        }
    }

    private companion object {
        const val TAG = "SentryChildBindings"
    }
}
