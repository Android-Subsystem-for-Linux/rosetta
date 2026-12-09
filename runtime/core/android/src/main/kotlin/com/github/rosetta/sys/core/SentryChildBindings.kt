package com.github.rosetta.sys.core

import android.content.Context
import android.content.Intent
import com.github.rosetta.worker.ServiceBinding
import com.github.rosetta.worker.WorkerManager
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerRef
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** The sentry holds its executor address spaces and optional auxiliary child workers (e.g. display). */
class SentryChildBindings(private val context: Context, parentScope: CoroutineScope) {
    private class ExecutorChild(val value: ExecutorBinding, val connection: ServiceBinding)

    private class AuxiliaryChild(val worker: WorkerRef, val connection: ServiceBinding)

    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val mutex = Mutex()
    private val executors = mutableMapOf<WorkerId, ExecutorChild>()
    private val auxiliary = mutableMapOf<WorkerId, AuxiliaryChild>()
    private var closed = false

    suspend fun retainExecutor(value: ExecutorBinding) {
        lateinit var candidate: ExecutorChild
        val intent = Intent().setClassName(context, value.worker.component)
            .putExtra(WorkerManager.EXTRA_LAUNCH, value.worker.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            value.id,
            {
                mutex.withLock {
                    if (executors[value.id] === candidate) executors.remove(value.id) else null
                }?.connection?.close()
            },
            scope,
        )
        candidate = ExecutorChild(value, binding)
        val child = mutex.withLock {
            check(!closed)
            executors.getOrPut(value.id) { candidate }
        }
        if (child !== candidate) {
            binding.close()
            check(child.value.worker.binder == value.worker.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(binding.connect().asBinder() == value.worker.binder)
            mutex.withLock {
                check(!closed && executors[value.id] === child && value.worker.binder.isBinderAlive)
            }
            retained = true
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    mutex.withLock { if (executors[value.id] === child) executors.remove(value.id) }
                    binding.close()
                }
            }
        }
    }

    /** Retains a non-executor child Worker (such as DisplayRole) until Sentry closes or it dies. */
    suspend fun retainAuxiliary(worker: WorkerRef) {
        lateinit var candidate: AuxiliaryChild
        val intent = Intent().setClassName(context, worker.component)
            .putExtra(WorkerManager.EXTRA_LAUNCH, worker.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            worker.id,
            {
                mutex.withLock {
                    if (auxiliary[worker.id] === candidate) auxiliary.remove(worker.id) else null
                }?.connection?.close()
            },
            scope,
        )
        candidate = AuxiliaryChild(worker, binding)
        val child = mutex.withLock {
            check(!closed)
            auxiliary.getOrPut(worker.id) { candidate }
        }
        if (child !== candidate) {
            binding.close()
            check(child.worker.binder == worker.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(binding.connect().asBinder() == worker.binder)
            mutex.withLock {
                check(!closed && auxiliary[worker.id] === child && worker.binder.isBinderAlive)
            }
            retained = true
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    mutex.withLock {
                        if (auxiliary[worker.id] ===
                            child
                        ) {
                            auxiliary.remove(worker.id)
                        }
                    }
                    binding.close()
                }
            }
        }
    }

    /** The live children other than retiring executors, for adoption by a new Supervisor. */
    suspend fun adoptable(retiring: Set<String>): List<WorkerRef> = mutex.withLock {
        val liveExecutors = executors.values
            .filter { it.value.worker.binder.isBinderAlive && it.value.id.value !in retiring }
            .map { it.value.worker }
        val liveAuxiliary = auxiliary.values
            .filter { it.worker.binder.isBinderAlive }
            .map { it.worker }
        liveExecutors + liveAuxiliary
    }

    suspend fun awaitExecutorDeath(value: ExecutorBinding) {
        val child = mutex.withLock { executors[value.id] }
        if (child == null) {
            check(!value.worker.binder.isBinderAlive) { "Executor death has not been established" }
            return
        }
        check(child.value.worker.binder == value.worker.binder) { "Executor birth changed" }
        // The death callback owns removal/unbinding. Keep importance and the
        // original death observer until the process has actually exited.
        child.connection.awaitDeath()
    }

    suspend fun close() {
        val bindings = mutex.withLock {
            closed = true
            executors.values.map { it.connection } + auxiliary.values.map { it.connection }
        }
        bindings.forEach { it.stop() }
        bindings.forEach { it.awaitDeath() }
        scope.coroutineContext.job.cancelAndJoin()
    }
}
