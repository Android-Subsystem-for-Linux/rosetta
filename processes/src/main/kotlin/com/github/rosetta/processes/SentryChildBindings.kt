package com.github.rosetta.processes

import android.content.Context
import android.content.Intent
import com.github.rosetta.processes.parcel.ExecutorBinding
import com.github.rosetta.processes.parcel.ExecutorSnapshot
import com.github.rosetta.processes.parcel.ExecutorUsage
import com.github.rosetta.processes.parcel.GoferBinding
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SentryChildren
import com.github.rosetta.processes.parcel.SystemId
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
class SentryChildBindings(private val context: Context) {
    private class GoferChild(val value: GoferBinding, val connection: ServiceBinding<IGofer>)
    private class ExecutorChild(
        val value: ExecutorBinding,
        val connection: ServiceBinding<IExecutor>,
    )
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mutex = Mutex()
    private var gofer: GoferChild? = null
    private val executors = mutableMapOf<SandboxId, ExecutorChild>()
    private var closed = false

    suspend fun retainGofer(value: GoferBinding, onDeath: () -> Unit) {
        lateinit var candidate: GoferChild
        val intent = Intent().setClassName(context, value.component)
            .putExtra(SystemManager.EXTRA_LAUNCH, value.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            IGofer.Stub::asInterface,
            { it.stop() },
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
            check(child.value.id == value.id && child.value.binder == value.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(binding.connect().asBinder() == value.binder)
            mutex.withLock { check(!closed && gofer === child && value.binder.isBinderAlive) }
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
        val intent = Intent().setClassName(context, value.component)
            .putExtra(SandboxManager.EXTRA_LAUNCH, value.launch)
        val binding = ServiceBinding(
            context,
            intent,
            Context.BIND_IMPORTANT or Context.BIND_AUTO_CREATE,
            IExecutor.Stub::asInterface,
            { it.stop() },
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
            check(child.value.binder == value.binder)
            child.connection.awaitConnected()
            return
        }
        var retained = false
        try {
            check(binding.connect().asBinder() == value.binder)
            mutex.withLock {
                check(!closed && executors[value.id] === child && value.binder.isBinderAlive)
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
            gofer?.value?.takeIf { it.binder.isBinderAlive },
            executors.values.filter { it.value.binder.isBinderAlive }.map {
                ExecutorSnapshot(it.value, usage[it.value.id.value] ?: ExecutorUsage.RETIRING)
            },
        )
    }

    suspend fun releaseGofer(id: SystemId) {
        mutex.withLock {
            gofer?.takeIf { it.value.id == id }?.also { gofer = null }
        }?.connection?.close()
    }

    suspend fun releaseExecutor(id: SandboxId) {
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
