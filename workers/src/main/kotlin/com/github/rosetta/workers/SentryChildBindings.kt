package com.github.rosetta.workers

import android.content.Context
import android.content.Intent
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorSnapshot
import com.github.rosetta.workers.parcel.ExecutorUsage
import com.github.rosetta.workers.parcel.GoferBinding
import com.github.rosetta.workers.parcel.SentryChildren
import com.github.rosetta.workers.parcel.WorkerId
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/** The sentry holds one gofer and its executor address spaces, including idle instances. */
class SentryChildBindings(
    private val context: Context,
    dispatcher: CoroutineDispatcher = Dispatchers.IO,
) {
    private class GoferChild(val value: GoferBinding, val connection: ServiceBinding)
    private class ExecutorChild(val value: ExecutorBinding, val connection: ServiceBinding)
    private val scope = CoroutineScope(SupervisorJob() + dispatcher)
    private val mutex = Mutex()
    private var gofer: GoferChild? = null
    private val executors = mutableMapOf<WorkerId, ExecutorChild>()
    private var closed = false

    suspend fun retainGofer(value: GoferBinding, onDeath: () -> Unit) {
        lateinit var candidate: GoferChild
        val intent = Intent().setClassName(context, value.worker.component)
            .putExtra(WorkerManager.EXTRA_LAUNCH, value.worker.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            value.id,
            {
                val removed = mutex.withLock {
                    if (gofer === candidate) {
                        gofer = null
                        true
                    } else {
                        false
                    }
                }
                if (removed) {
                    try {
                        onDeath()
                    } finally {
                        candidate.connection.close()
                    }
                }
            },
            scope,
        )
        candidate = GoferChild(value, binding)
        val child = mutex.withLock {
            check(!closed)
            gofer ?: candidate.also { gofer = it }
        }
        if (child !== candidate) {
            binding.close()
            check(child.value.id == value.id && child.value.worker.binder == value.worker.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(binding.connect().asBinder() == value.worker.binder)
            mutex.withLock {
                check(!closed && gofer === child && value.worker.binder.isBinderAlive)
            }
            retained = true
        } finally {
            if (!retained) {
                withContext(NonCancellable) {
                    mutex.withLock { if (gofer === child) gofer = null }
                    binding.close()
                }
            }
        }
    }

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

    suspend fun snapshot(usage: Map<String, ExecutorUsage>): SentryChildren = mutex.withLock {
        SentryChildren(
            gofer?.value?.takeIf { it.worker.binder.isBinderAlive },
            executors.values.filter { it.value.worker.binder.isBinderAlive }.map {
                ExecutorSnapshot(it.value, usage[it.value.id.value] ?: ExecutorUsage.RETIRING)
            },
        )
    }

    suspend fun releaseGofer(id: WorkerId) {
        mutex.withLock {
            gofer?.takeIf { it.value.id == id }?.also { gofer = null }
        }?.connection?.close()
    }

    suspend fun releaseExecutor(id: WorkerId) {
        mutex.withLock { executors.remove(id) }?.connection?.close()
    }

    suspend fun close() {
        val bindings = mutex.withLock {
            closed = true
            listOfNotNull(gofer?.connection) + executors.values.map { it.connection }.also {
                gofer = null
                executors.clear()
            }
        }
        bindings.forEach { it.close() }
        scope.coroutineContext.job.cancelAndJoin()
    }
}
