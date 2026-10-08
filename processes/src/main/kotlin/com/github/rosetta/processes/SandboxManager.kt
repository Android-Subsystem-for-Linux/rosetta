package com.github.rosetta.processes

import android.content.Context
import android.content.Intent
import android.os.ParcelFileDescriptor
import com.github.rosetta.processes.parcel.ExecutorBinding
import com.github.rosetta.processes.parcel.ExecutorBootstrap
import com.github.rosetta.processes.parcel.ProcessState
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SandboxLaunch
import com.github.rosetta.processes.parcel.SandboxRole
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Executors are a collection; the one-shot probe is a single temporary operation. */
class SandboxManager(private val context: Context, private val database: RosettaDatabase) {
    private class ProbeConnection(
        val launch: SandboxLaunch.Probe,
        val binding: ServiceBinding<IProbe>,
    )
    private val dao = database.sandboxes()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mutex = Mutex()
    private val executors = mutableMapOf<SandboxId, ServiceBinding<IExecutor>>()
    private var probe: ProbeConnection? = null
    private val components = (0 until SandboxServiceGroup.Count).map { SandboxServiceGroup.of(it) }

    @Volatile private var closed = false

    class ComponentsExhausted : IllegalStateException("Sandbox components exhausted")

    private suspend fun availableComponent(): String {
        val occupied = dao.all().mapNotNull { it.component }.toSet()
        return components.firstOrNull { it.name !in occupied }?.name ?: throw ComponentsExhausted()
    }

    suspend fun reserveExecutor(launch: SandboxLaunch.Executor) = database.transaction {
        dao.createExecutor(launch, availableComponent())
    }

    suspend fun reserveProbe(launch: SandboxLaunch.Probe) = database.transaction {
        dao.createProbe(launch, availableComponent())
    }

    private suspend fun component(launch: SandboxLaunch): String {
        val row = requireNotNull(dao.get(launch.id))
        check(row.role == launch.role && row.state != ProcessState.DEAD)
        return requireNotNull(row.component).also { name ->
            check(components.any { it.name == name })
        }
    }

    private fun intent(launch: SandboxLaunch, name: String) =
        Intent().setClassName(context, name).putExtra(EXTRA_LAUNCH, launch)

    private fun executorConnection(
        launch: SandboxLaunch.Executor,
        name: String,
        recovering: Boolean,
    ) = ServiceBinding(
        context,
        intent(launch, name),
        Context.BIND_IMPORTANT or if (recovering) 0 else Context.BIND_AUTO_CREATE,
        IExecutor.Stub::asInterface,
        { it.stop() },
        { dead(launch.id, name) },
        scope,
    )

    private suspend fun installExecutor(id: SandboxId, binding: ServiceBinding<IExecutor>) {
        val installed = mutex.withLock {
            check(!closed)
            if (id in executors) {
                false
            } else {
                executors[id] = binding
                true
            }
        }
        if (!installed) {
            binding.close()
            error("Executor connection already exists")
        }
    }

    suspend fun launchExecutor(
        launch: SandboxLaunch.Executor,
        resources: ExecutorBootstrap,
        memory: ParcelFileDescriptor,
        control: ParcelFileDescriptor,
    ): ExecutorBinding {
        val name = component(launch)
        val binding = executorConnection(launch, name, false)
        installExecutor(launch.id, binding)
        val target = binding.connect()
        val ready = binding.call { target.attach(resources, memory, control) }
        check(ready.capacity > 0 && dao.ready(launch.id, name) == 1)
        return ExecutorBinding(launch, name, target, ready)
    }

    suspend fun adoptExecutor(value: ExecutorBinding) {
        val name = component(value.launch)
        check(value.component == name)
        val binding = executorConnection(value.launch, name, true)
        installExecutor(value.id, binding)
        check(binding.connect().asBinder() == value.binder) {
            "Executor replacement cannot be adopted"
        }
        check(dao.ready(value.id, name) == 1)
    }

    private fun probeConnection(launch: SandboxLaunch.Probe, name: String, recovering: Boolean) =
        ProbeConnection(
            launch,
            ServiceBinding(
                context,
                intent(launch, name),
                Context.BIND_IMPORTANT or if (recovering) 0 else Context.BIND_AUTO_CREATE,
                IProbe.Stub::asInterface,
                { it.stop() },
                { dead(launch.id, name) },
                scope,
            ),
        )

    suspend fun launchProbe(launch: SandboxLaunch.Probe): IProbe {
        val name = component(launch)
        val child = probeConnection(launch, name, false)
        val installed = mutex.withLock {
            check(!closed)
            if (probe == null) {
                probe = child
                true
            } else {
                false
            }
        }
        if (!installed) {
            child.binding.close()
            error("Only one probe operation may run")
        }
        val target = child.binding.connect()
        check(dao.ready(launch.id, name) == 1)
        return target
    }

    suspend fun stopExecutor(id: SandboxId) {
        dao.stopping(id)
        mutex.withLock { executors[id] }?.stop()
    }
    suspend fun stopProbe(id: SandboxId) {
        dao.stopping(id)
        mutex.withLock { probe?.takeIf { it.launch.id == id }?.binding }?.stop()
    }
    suspend fun awaitExecutorDeath(id: SandboxId) {
        mutex.withLock { executors[id] }?.awaitDeath()
    }
    suspend fun awaitProbeDeath(id: SandboxId) {
        mutex.withLock { probe?.takeIf { it.launch.id == id }?.binding }?.awaitDeath()
    }

    suspend fun retireOrphan(row: RosettaDatabase.SandboxRow) {
        val name = row.component ?: return
        when (row.role) {
            SandboxRole.EXECUTOR -> {
                val owner = requireNotNull(dao.executor(row.id))
                val launch = SandboxLaunch.Executor(
                    row.id,
                    owner.ownerSentryId,
                    owner.nativeThreads,
                )
                val existing = mutex.withLock { executors[row.id] }
                if (existing == null) {
                    val binding = executorConnection(launch, name, true)
                    installExecutor(row.id, binding)
                    runCatching {
                        binding.connect()
                    }.onFailure { currentCoroutineContext().ensureActive() }
                }
                stopExecutor(row.id)
            }

            SandboxRole.PROBE -> {
                val operation = requireNotNull(dao.probe(row.id))
                val temporary =
                    probeConnection(SandboxLaunch.Probe(row.id, operation.operationId), name, true)
                try {
                    runCatching {
                        temporary.binding.connect()
                    }.onFailure { currentCoroutineContext().ensureActive() }
                    dao.stopping(row.id)
                    temporary.binding.stop()
                    temporary.binding.awaitDeath()
                } finally {
                    temporary.binding.close()
                }
            }
        }
    }

    private suspend fun dead(id: SandboxId, component: String) {
        if (closed || dao.dead(id, component) != 1) return
        dao.retire(id)
        mutex.withLock {
            executors.remove(id)
            if (probe?.launch?.id == id) probe = null
        }
    }

    suspend fun close() {
        val activeProbe = mutex.withLock { probe }
        activeProbe?.let {
            stopProbe(it.launch.id)
            awaitProbeDeath(it.launch.id)
        }
        val bindings = mutex.withLock {
            closed = true
            executors.values.toList().also {
                executors.clear()
                probe = null
            }
        }
        bindings.forEach { it.close() }
        activeProbe?.binding?.close()
        scope.coroutineContext.job.cancelAndJoin()
    }

    companion object {
        const val EXTRA_LAUNCH = "rosetta.sandbox.launch"
    }
}
