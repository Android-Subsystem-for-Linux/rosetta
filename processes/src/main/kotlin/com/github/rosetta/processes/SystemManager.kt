package com.github.rosetta.processes

import android.content.Context
import android.content.Intent
import android.os.Process
import com.github.rosetta.processes.parcel.GoferBinding
import com.github.rosetta.processes.parcel.ProcessState
import com.github.rosetta.processes.parcel.SystemId
import com.github.rosetta.processes.parcel.SystemLaunch
import com.github.rosetta.processes.parcel.SystemRole
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Supervisor keeps one connection group per sentry, with at most one gofer. */
class SystemManager(private val context: Context, private val database: RosettaDatabase) {
    private class GoferConnection(
        val launch: SystemLaunch.Gofer,
        val binding: ServiceBinding<IGofer>,
    )
    private class SentryConnections(val binding: ServiceBinding<ISentry>) {
        val ready = CompletableDeferred<ISentry>()
        var gofer: GoferConnection? = null
        var dead = false
    }

    private val dao = database.systems()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val mutex = Mutex()
    private val sentries = mutableMapOf<SystemId, SentryConnections>()
    private val components = (0 until SystemServiceGroup.Count).map { SystemServiceGroup.of(it) }

    @Volatile private var closed = false
    var onSentryDeath: suspend (SystemId) -> Unit = {}

    private suspend fun availableComponent(): String {
        val occupied = dao.all().mapNotNull { it.component }.toSet()
        return components.firstOrNull { it.name !in occupied }?.name
            ?: error("System components exhausted")
    }

    suspend fun reserveSentry(launch: SystemLaunch.Sentry) = database.transaction {
        dao.createSentry(launch, availableComponent())
    }

    suspend fun reserveGofer(launch: SystemLaunch.Gofer) = database.transaction {
        dao.createGofer(launch, availableComponent())
    }

    private fun intent(launch: SystemLaunch, component: String) =
        Intent().setClassName(context, component).putExtra(EXTRA_LAUNCH, launch)

    private suspend fun component(launch: SystemLaunch): String {
        val row = requireNotNull(dao.get(launch.id))
        check(row.role == launch.role && row.state != ProcessState.DEAD)
        return requireNotNull(row.component).also { name ->
            check(components.any { it.name == name })
        }
    }

    suspend fun connectSentry(launch: SystemLaunch.Sentry, recovering: Boolean = false): ISentry {
        mutex.withLock { sentries[launch.id] }?.let { return it.ready.await() }
        val name = component(launch)
        val record = requireNotNull(dao.get(launch.id))
        val binding = ServiceBinding(
            context,
            intent(launch, name),
            Context.BIND_IMPORTANT or if (recovering) 0 else Context.BIND_AUTO_CREATE,
            ISentry.Stub::asInterface,
            { it.stop() },
            { deadSentry(launch.id, name) },
            scope,
        )
        val candidate = SentryConnections(binding)
        val group = mutex.withLock {
            check(!closed)
            sentries.getOrPut(launch.id) { candidate }
        }
        if (group !== candidate) binding.close()
        if (group === candidate) {
            runCatching {
                val target = binding.connect()
                val description = binding.call { target.describeProcess() }
                check(description.id == launch.id && description.containerId == launch.containerId)
                verify(description.processToken, description.pid, description.uid, record)
                check(
                    dao.describe(
                        launch.id,
                        description.processToken,
                        description.pid,
                        description.uid,
                    ) ==
                        1,
                )
                target
            }.fold(group.ready::complete, group.ready::completeExceptionally)
        }
        return group.ready.await()
    }

    private fun goferConnection(launch: SystemLaunch.Gofer, name: String, recovering: Boolean) =
        GoferConnection(
            launch,
            ServiceBinding(
                context,
                intent(launch, name),
                Context.BIND_IMPORTANT or if (recovering) 0 else Context.BIND_AUTO_CREATE,
                IGofer.Stub::asInterface,
                { it.stop() },
                { deadGofer(launch, name) },
                scope,
            ),
        )

    suspend fun connectGofer(
        launch: SystemLaunch.Gofer,
        recovering: Boolean = false,
        expected: GoferBinding? = null,
    ): GoferBinding {
        val name = component(launch)
        val record = requireNotNull(dao.get(launch.id))
        val child = goferConnection(launch, name, recovering)
        val installed = mutex.withLock {
            check(!closed)
            val parent = requireNotNull(sentries[launch.ownerSentryId])
            if (parent.gofer == null) {
                parent.gofer = child
                true
            } else {
                false
            }
        }
        if (!installed) {
            child.binding.close()
            error("A sentry already has a gofer connection")
        }
        val target = child.binding.connect()
        expected?.let {
            check(it.launch == launch && it.component == name && it.binder == target.asBinder())
        }
        val description = child.binding.call { target.describeProcess() }
        check(
            description.id == launch.id &&
                description.ownerSentryId == launch.ownerSentryId,
        )
        verify(description.processToken, description.pid, description.uid, record)
        check(
            dao.describe(
                launch.id,
                description.processToken,
                description.pid,
                description.uid,
            ) == 1,
        )
        check(dao.ready(launch.id, name) == 1)
        return GoferBinding(launch, name, target)
    }

    private fun verify(token: String, pid: Int, uid: Int, record: RosettaDatabase.SystemRow) {
        check(token.isNotEmpty() && pid > 0 && uid == Process.myUid())
        record.processToken?.let { check(it == token && record.pid == pid && record.uid == uid) }
    }

    suspend fun readySentry(id: SystemId) {
        check(dao.ready(id, requireNotNull(dao.get(id)?.component)) == 1)
    }

    suspend fun sentry(id: SystemId): ISentry? = mutex.withLock { sentries[id]?.binding?.endpoint }

    private suspend fun gofer(id: SystemId): ServiceBinding<IGofer>? = mutex.withLock {
        sentries.values.firstNotNullOfOrNull { parent ->
            parent.gofer?.takeIf { it.launch.id == id }?.binding
        }
    }

    suspend fun <T> sentryCall(id: SystemId, action: (ISentry) -> T): T {
        val binding = requireNotNull(mutex.withLock { sentries[id]?.binding })
        return binding.call { action(requireNotNull(binding.endpoint)) }
    }

    suspend fun stopSentry(id: SystemId) {
        dao.stopping(id)
        mutex.withLock { sentries[id]?.binding }?.stop()
    }

    suspend fun stopGofer(id: SystemId) {
        dao.stopping(id)
        gofer(id)?.stop()
    }
    suspend fun awaitSentryDeath(id: SystemId) {
        mutex.withLock { sentries[id]?.binding }?.awaitDeath()
    }
    suspend fun awaitGoferDeath(id: SystemId) {
        gofer(id)?.awaitDeath()
    }

    private suspend fun deadSentry(id: SystemId, component: String) {
        if (closed || dao.dead(id, component) != 1) return
        onSentryDeath(id)
        mutex.withLock {
            sentries[id]?.let {
                it.dead = true
                if (it.gofer == null) sentries.remove(id)
            }
        }
    }

    private suspend fun deadGofer(launch: SystemLaunch.Gofer, component: String) {
        if (closed || dao.dead(launch.id, component) != 1) return
        dao.retireGofer(launch.id)
        mutex.withLock {
            sentries[launch.ownerSentryId]?.let { parent ->
                if (parent.gofer?.launch?.id == launch.id) parent.gofer = null
                if (parent.dead && parent.gofer == null) sentries.remove(launch.ownerSentryId)
            }
        }
    }

    suspend fun retireOrphan(row: RosettaDatabase.SystemRow) {
        val name = row.component ?: return
        when (row.role) {
            SystemRole.SENTRY -> {
                val owner = requireNotNull(dao.sentry(row.id))
                val spec = requireNotNull(database.containers().get(owner.containerId)).specJson
                runCatching {
                    connectSentry(SystemLaunch.Sentry(row.id, owner.containerId, spec), true)
                }.onFailure { currentCoroutineContext().ensureActive() }
                stopSentry(row.id)
            }

            SystemRole.GOFER -> {
                if (gofer(row.id) != null) {
                    stopGofer(row.id)
                    return
                }
                val owner = requireNotNull(dao.gofer(row.id))
                val temporary =
                    goferConnection(SystemLaunch.Gofer(row.id, owner.ownerSentryId), name, true)
                try {
                    runCatching { temporary.binding.connect() }
                        .onFailure { currentCoroutineContext().ensureActive() }
                    dao.stopping(row.id)
                    temporary.binding.stop()
                    temporary.binding.awaitDeath()
                } finally {
                    temporary.binding.close()
                }
            }
        }
    }

    suspend fun close() {
        val bindings = mutex.withLock {
            closed = true
            sentries.values.flatMap {
                listOfNotNull(it.binding, it.gofer?.binding)
            }.also { sentries.clear() }
        }
        bindings.forEach { it.close() }
        scope.coroutineContext.job.cancelAndJoin()
    }

    companion object {
        const val EXTRA_LAUNCH = "rosetta.system.launch"
    }
}
