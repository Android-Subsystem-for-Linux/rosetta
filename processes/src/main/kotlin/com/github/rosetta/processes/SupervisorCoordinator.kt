package com.github.rosetta.processes

import android.content.Context
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ContainerParams
import com.github.rosetta.processes.parcel.ExecutorBinding
import com.github.rosetta.processes.parcel.ExecutorBootstrap
import com.github.rosetta.processes.parcel.ExecutorSnapshot
import com.github.rosetta.processes.parcel.ExecutorUsage
import com.github.rosetta.processes.parcel.GoferBinding
import com.github.rosetta.processes.parcel.ProcessState
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SandboxInfo
import com.github.rosetta.processes.parcel.SandboxLaunch
import com.github.rosetta.processes.parcel.SandboxRole
import com.github.rosetta.processes.parcel.SentryBootstrap
import com.github.rosetta.processes.parcel.SystemId
import com.github.rosetta.processes.parcel.SystemInfo
import com.github.rosetta.processes.parcel.SystemLaunch
import com.github.rosetta.processes.parcel.SystemRole
import java.io.File
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** Container orchestration over two independent process families. */
class SupervisorCoordinator(
    private val context: Context,
    private val systems: SystemManager,
    private val sandboxes: SandboxManager,
    private val database: RosettaDatabase,
    private val platform: HostPlatform,
) : AutoCloseable {
    private val containerDao = database.containers()
    private val systemDao = database.systems()
    private val sandboxDao = database.sandboxes()
    private val containers = ConcurrentHashMap<String, ContainerBinder>()
    private suspend fun <T> transaction(action: suspend () -> T): T = database.transaction(action)
    private fun changed(count: Int) {
        check(count == 1) { "Object disappeared or state conflicted" }
    }
    private fun <T> fromBinder(action: suspend () -> T): T {
        val uid = Binder.getCallingUid()
        check(uid == Process.myUid() || uid == SHELL_UID || uid == 0)
        return runBlocking(Dispatchers.IO) { action() }
    }

    init {
        systems.onSentryDeath = ::sentryDied
        platform.reserveProbe = { launch -> reserveSandbox { sandboxes.reserveProbe(launch) } }
    }

    suspend fun recover() {
        val adoptedGofers = mutableSetOf<SystemId>()
        val adoptedExecutors = mutableSetOf<SandboxId>()
        val sentries = systemDao.all().filter {
            it.role == SystemRole.SENTRY && it.state != ProcessState.DEAD
        }
        for (record in sentries) {
            recoverSentry(record, adoptedGofers, adoptedExecutors)
        }
        retireUnclaimedChildren(adoptedGofers, adoptedExecutors)
    }

    // Recovery is a process boundary: retire a partially adopted tree on any failure.
    @Suppress("TooGenericExceptionCaught")
    private suspend fun recoverSentry(
        record: RosettaDatabase.SystemRow,
        adoptedGofers: MutableSet<SystemId>,
        adoptedExecutors: MutableSet<SandboxId>,
    ) {
        if (record.state != ProcessState.READY) {
            systems.retireOrphan(record)
            systems.awaitSentryDeath(record.id)
            return
        }
        try {
            reconnectSentry(record.id)
            val children = systems.sentryCall(record.id) { it.children() }
            children.gofer?.let { value ->
                val child = requireNotNull(systemDao.gofer(value.id))
                check(child.ownerSentryId == record.id && value.launch.ownerSentryId == record.id)
                systems.connectGofer(value.launch, true, value)
                adoptedGofers.add(value.id)
            }
            children.executors.forEach { snapshot ->
                if (adoptExecutor(record.id, snapshot)) adoptedExecutors.add(snapshot.binding.id)
            }
        } catch (error: Throwable) {
            currentCoroutineContext().ensureActive()
            android.util.Log.w(TAG, "Sentry recovery failed: " + record.id.value, error)
            systems.stopSentry(record.id)
            systems.awaitSentryDeath(record.id)
        }
    }

    private suspend fun reconnectSentry(id: SystemId) {
        val ownership = requireNotNull(systemDao.sentry(id))
        val row = requireNotNull(containerDao.get(ownership.containerId))
        systems.connectSentry(SystemLaunch.Sentry(id, row.id, row.specJson), true)
        val state = systems.sentryCall(id) {
            it.reconnectHost(SentryHostStub(SentryHost(row.id, id)), platform)
        }
        check(
            row.status != ContainerInfo.STATE_STOPPED || state.state == ContainerInfo.STATE_STOPPED,
        )
        platform.adoptVerified(state.memoryBackend)
        transaction {
            changed(containerDao.recover(row.id, id, state.state, state.exitCode))
            if (state.logicalCapacity > 0) {
                containerDao.initialCapacity(row.id, id, state.logicalCapacity)
                check(containerDao.get(row.id)?.logicalCapacity == state.logicalCapacity)
            }
        }
        systems.readySentry(id)
        val container = ContainerBinder(row.id, id)
        containers[row.id] = container
        if (state.state == ContainerInfo.STATE_STOPPED) container.notifyExit(state.exitCode)
    }

    private suspend fun adoptExecutor(owner: SystemId, snapshot: ExecutorSnapshot): Boolean {
        val value = snapshot.binding
        val child = requireNotNull(sandboxDao.executor(value.id))
        check(
            child.ownerSentryId == owner && value.launch.ownerSentryId == owner &&
                child.nativeThreads == value.launch.nativeThreads,
        )
        val record = requireNotNull(sandboxDao.get(value.id))
        if (snapshot.usage == ExecutorUsage.RETIRING || record.state == ProcessState.STOPPING) {
            sandboxes.retireOrphan(record)
            sandboxes.awaitExecutorDeath(value.id)
            return false
        }
        sandboxes.adoptExecutor(value)
        return true
    }

    private suspend fun retireUnclaimedChildren(
        adoptedGofers: Set<SystemId>,
        adoptedExecutors: Set<SandboxId>,
    ) {
        val gofers = systemDao.all().filter {
            it.role == SystemRole.GOFER && it.state != ProcessState.DEAD && it.id !in adoptedGofers
        }
        for (row in gofers) {
            systems.retireOrphan(row)
            systems.awaitGoferDeath(row.id)
        }
        val orphans = sandboxDao.all().filter {
            it.state != ProcessState.DEAD &&
                (it.role == SandboxRole.PROBE || it.id !in adoptedExecutors)
        }
        for (row in orphans) {
            sandboxes.retireOrphan(row)
            when (row.role) {
                SandboxRole.PROBE -> sandboxes.awaitProbeDeath(row.id)
                SandboxRole.EXECUTOR -> sandboxes.awaitExecutorDeath(row.id)
            }
        }
    }

    suspend fun createContainer(params: ContainerParams): IContainer {
        require(params.containerId.isNotEmpty() && params.specJson.isNotEmpty())
        val launch = SystemLaunch.Sentry(
            SystemId(UUID.randomUUID().toString()),
            params.containerId,
            params.specJson,
        )
        transaction {
            check(containerDao.get(params.containerId) == null) { "Container already exists" }
            containerDao.insert(RosettaDatabase.ContainerRow(params.containerId, params.specJson))
            systems.reserveSentry(launch)
        }
        val container = ContainerBinder(params.containerId, launch.id)
        containers[params.containerId] = container
        var initialized = false
        try {
            systems.connectSentry(launch)
            val memoryBackend = platform.currentBackend()
            systems.sentryCall(launch.id) {
                it.initialize(
                    SentryBootstrap(
                        context.cacheDir.absolutePath,
                        File(context.dataDir, "databases/rosetta.db").absolutePath,
                        memoryBackend,
                    ),
                    SentryHostStub(SentryHost(params.containerId, launch.id)),
                    platform,
                )
            }
            systems.readySentry(launch.id)
            transaction {
                changed(
                    containerDao.state(
                        params.containerId,
                        launch.id,
                        listOf(ContainerInfo.STATE_CREATING),
                        ContainerInfo.STATE_CREATED,
                        0,
                    ),
                )
            }
            initialized = true
            return container
        } finally {
            if (!initialized) {
                withContext(NonCancellable) {
                    runCatching { container.deleteInternal() }
                }
            }
        }
    }

    suspend fun getContainer(id: String): IContainer? {
        val row = containerDao.get(id)
        val owner = systemDao.containerSentry(id)?.id
        return when {
            row == null -> null

            row.status != ContainerInfo.STATE_STOPPED &&
                (owner == null || systems.sentry(owner) == null) -> null

            else -> containers.compute(id) { _, existing ->
                if (existing != null &&
                    existing.owner == owner
                ) {
                    existing
                } else {
                    ContainerBinder(id, owner)
                }
            }
        }
    }
    suspend fun listContainers(): List<ContainerInfo> = containerDao.all().map {
        ContainerInfo(it.id, it.status, it.exitCode, systemDao.containerSentry(it.id)?.id)
    }
    suspend fun listSystems(): List<SystemInfo> = systemDao.all().map {
        val sentry = systemDao.sentry(it.id)
        val gofer = systemDao.gofer(it.id)
        SystemInfo(
            it.id,
            it.role,
            it.component,
            it.state,
            sentry?.containerId
                ?: gofer?.ownerSentryId?.let { owner -> systemDao.sentry(owner) }?.containerId,
            gofer?.ownerSentryId,
            it.pid,
            it.uid,
        )
    }
    suspend fun listSandboxes(): List<SandboxInfo> {
        val usage = systemDao.all().filter {
            it.role == SystemRole.SENTRY &&
                it.state == ProcessState.READY
        }
            .flatMap {
                runCatching {
                    systems.sentryCall(it.id) { s -> s.children().executors }
                }.getOrDefault(emptyList())
            }
            .associate { it.binding.id to it.usage }
        return sandboxDao.all().map {
            SandboxInfo(
                it.id,
                it.role,
                it.component,
                it.state,
                sandboxDao.executor(it.id)?.ownerSentryId,
                sandboxDao.probe(it.id)?.operationId,
                usage[it.id],
            )
        }
    }
    suspend fun stopSystem(id: SystemId) {
        when (systemDao.get(id)?.role) {
            SystemRole.SENTRY -> systems.stopSentry(id)

            SystemRole.GOFER -> {
                systemDao.gofer(id)?.ownerSentryId?.let { owner ->
                    runCatching { systems.sentry(owner)?.releaseGofer(id) }
                }
                systems.stopGofer(id)
            }

            null -> Unit
        }
    }
    suspend fun stopSandbox(id: SandboxId) {
        when (sandboxDao.get(id)?.role) {
            SandboxRole.EXECUTOR -> {
                sandboxDao.executor(id)?.ownerSentryId?.let { owner ->
                    runCatching { systems.sentry(owner)?.releaseExecutor(id) }
                }
                sandboxes.stopExecutor(id)
            }

            SandboxRole.PROBE -> sandboxes.stopProbe(id)

            null -> Unit
        }
    }

    private suspend fun reserveSandbox(action: suspend () -> Unit) {
        try {
            action()
            return
        } catch (_: SandboxManager.ComponentsExhausted) {}
        systemDao.all().filter {
            it.role == SystemRole.SENTRY && it.state == ProcessState.READY
        }.forEach {
            runCatching { systems.sentryCall(it.id) { s -> s.trimIdleExecutors() } }
        }
        withTimeout(COMPONENT_RELEASE_TIMEOUT_MS) {
            while (sandboxDao.all().count { it.component != null } >=
                SandboxServiceGroup.Count
            ) {
                delay(COMPONENT_RELEASE_POLL_MS)
            }
        }
        action()
    }

    inner class SentryHost(private val containerId: String, private val owner: SystemId) {
        suspend fun authorizeCaller(uid: Int, pid: Int): Boolean = systemDao.get(owner)?.let {
            it.state != ProcessState.DEAD && it.role == SystemRole.SENTRY && it.uid == uid &&
                it.pid == pid
        } == true
        private suspend fun requireOwner() {
            check(
                systemDao.containerSentry(containerId)?.id == owner &&
                    containerDao.get(containerId)?.status != ContainerInfo.STATE_STOPPED,
            )
        }
        suspend fun spawnExecutor(
            resources: ExecutorBootstrap,
            memory: ParcelFileDescriptor,
            control: ParcelFileDescriptor,
        ): ExecutorBinding {
            val launch = SandboxLaunch.Executor(
                SandboxId(UUID.randomUUID().toString()),
                owner,
                (resources.maximumThreads - 1),
            )
            reserveSandbox {
                transaction {
                    requireOwner()
                    sandboxes.reserveExecutor(launch)
                }
            }
            var attached = false
            try {
                val value = sandboxes.launchExecutor(launch, resources, memory, control)
                val capacity = transaction {
                    requireOwner()
                    containerDao.initialCapacity(containerId, owner, value.ready.capacity)
                    val minimum = requireNotNull(containerDao.get(containerId)).logicalCapacity
                    check(minimum > 0 && value.ready.capacity >= minimum)
                    minimum
                }
                attached = true
                return value.copy(ready = value.ready.copy(capacity = capacity))
            } finally {
                if (!attached) withContext(NonCancellable) { sandboxes.stopExecutor(launch.id) }
            }
        }
        suspend fun spawnGofer(): GoferBinding {
            val launch = SystemLaunch.Gofer(SystemId(UUID.randomUUID().toString()), owner)
            transaction {
                requireOwner()
                systems.reserveGofer(launch)
            }
            var connected = false
            try {
                return systems.connectGofer(launch).also { connected = true }
            } finally {
                if (!connected) withContext(NonCancellable) { systems.stopGofer(launch.id) }
            }
        }
        suspend fun containerExited(code: Int) {
            if (containerDao.state(
                    containerId,
                    owner,
                    LIVE_CONTAINER_STATES,
                    ContainerInfo.STATE_STOPPED,
                    code,
                ) ==
                1
            ) {
                containers[containerId]?.takeIf { it.owner == owner }?.notifyExit(code)
            }
        }
    }

    private suspend fun sentryDied(owner: SystemId) {
        val sentry = systemDao.sentry(owner) ?: return
        val id = sentry.containerId
        containerDao.state(
            id,
            owner,
            LIVE_CONTAINER_STATES,
            ContainerInfo.STATE_STOPPED,
            KILLED_EXIT_CODE,
        )
        containerDao.get(id)?.let {
            containers[id]?.takeIf { c -> c.owner == owner }?.notifyExit(it.exitCode)
        }
        systemDao.sentryGofer(owner)?.let { systems.stopGofer(it.id) }
        sandboxDao.executors(owner).forEach { sandboxes.stopExecutor(it.id) }
    }

    private suspend fun stopOwned(owner: SystemId) {
        val gofer = systemDao.sentryGofer(owner)?.id
        val executors = sandboxDao.executors(owner).map { it.id }
        systems.stopSentry(owner)
        executors.forEach {
            runCatching { systems.sentry(owner)?.releaseExecutor(it) }
            sandboxes.stopExecutor(it)
        }
        gofer?.let {
            runCatching { systems.sentry(owner)?.releaseGofer(it) }
            systems.stopGofer(it)
        }
        executors.forEach { sandboxes.awaitExecutorDeath(it) }
        gofer?.let { systems.awaitGoferDeath(it) }
        systems.awaitSentryDeath(owner)
        check(systemDao.get(owner)?.state == ProcessState.DEAD)
        check(sandboxDao.executors(owner).isEmpty() && systemDao.sentryGofer(owner) == null)
    }

    private inner class ContainerBinder(val id: String, val owner: SystemId?) : IContainer.Stub() {
        private val listenersMutex = Mutex()
        private val deletionMutex = Mutex()
        private val listeners = mutableListOf<IContainerListener>()
        private var exited: Int? = null

        @Volatile private var deleted = false

        private suspend fun row(): RosettaDatabase.ContainerRow {
            check(!deleted && systemDao.containerSentry(id)?.id == owner) { "Container destroyed" }
            return requireNotNull(containerDao.get(id))
        }

        private suspend fun liveOwner(): SystemId {
            check(row().status != ContainerInfo.STATE_STOPPED) { "Container stopped" }
            return requireNotNull(owner) { "Container has no live sentry" }
        }

        suspend fun notifyExit(code: Int) {
            val targets = listenersMutex.withLock {
                if (exited != null) return
                exited = code
                listeners.toList().also { listeners.clear() }
            }
            targets.forEach { listener ->
                withContext(Dispatchers.IO) { runCatching { listener.onExit(code) } }
            }
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) = fromBinder {
            val activeOwner = liveOwner()
            systems.sentryCall(activeOwner) { it.start(stdio) }
            changed(
                containerDao.state(
                    id,
                    activeOwner,
                    listOf(ContainerInfo.STATE_CREATED, ContainerInfo.STATE_PAUSED),
                    ContainerInfo.STATE_RUNNING,
                    0,
                ),
            )
        }
        override fun pause() = fromBinder {
            val activeOwner = liveOwner()
            systems.sentryCall(activeOwner) { it.pause() }
            changed(
                containerDao.state(
                    id,
                    activeOwner,
                    listOf(ContainerInfo.STATE_RUNNING),
                    ContainerInfo.STATE_PAUSED,
                    0,
                ),
            )
        }
        override fun resume() = fromBinder {
            val activeOwner = liveOwner()
            systems.sentryCall(activeOwner) { it.resume() }
            changed(
                containerDao.state(
                    id,
                    activeOwner,
                    listOf(ContainerInfo.STATE_PAUSED),
                    ContainerInfo.STATE_RUNNING,
                    0,
                ),
            )
        }
        override fun signal(signo: Int, all: Boolean) = fromBinder {
            row()
            owner?.let { systems.sentryCall(it) { target -> target.signal(signo, all) } }
            Unit
        }
        override fun state(): ContainerInfo = fromBinder {
            val record = row()
            ContainerInfo(record.id, record.status, record.exitCode, owner)
        }
        override fun exec(argv: Array<String>, stdio: Array<ParcelFileDescriptor?>): IExecSession =
            fromBinder {
                val activeOwner = liveOwner()
                systems.sentryCall(activeOwner) { it.exec(argv, stdio) }
            }
        override fun delete() = fromBinder { deleteInternal() }

        suspend fun deleteInternal() = deletionMutex.withLock {
            if (deleted) return@withLock
            row()
            owner?.let { stopOwned(it) }
            database.removeNativePartitions(id)
            withContext(Dispatchers.IO) {
                val hash = MessageDigest.getInstance(
                    "SHA-256",
                ).digest(id.toByteArray(Charsets.UTF_8))
                    .joinToString("") { "%02x".format(it.toInt() and 255) }
                val directory = File(context.cacheDir, "native-cache/" + hash)
                check(!directory.exists() || directory.deleteRecursively()) {
                    "Cache directory cleanup failed"
                }
            }
            transaction {
                owner?.let {
                    systemDao.deleteSentry(it)
                    changed(systemDao.deleteDead(it))
                }
                changed(containerDao.delete(id))
            }
            deleted = true
            containers.remove(id, this)
        }

        override fun addListener(listener: IContainerListener) = fromBinder {
            val record = row()
            if (record.status == ContainerInfo.STATE_STOPPED) notifyExit(record.exitCode)
            val code = listenersMutex.withLock {
                exited.also {
                    if (it ==
                        null
                    ) {
                        listeners.add(listener)
                    }
                }
            }
            code?.let { withContext(Dispatchers.IO) { runCatching { listener.onExit(it) } } }
            Unit
        }
        override fun removeListener(listener: IContainerListener) = fromBinder {
            listenersMutex.withLock { listeners.remove(listener) }
            Unit
        }
    }

    override fun close() {
        database.close()
    }

    private companion object {
        const val COMPONENT_RELEASE_TIMEOUT_MS = 20_000L
        const val COMPONENT_RELEASE_POLL_MS = 20L
        val KILLED_EXIT_CODE = 128 + android.system.OsConstants.SIGKILL
        const val SHELL_UID = 2000 // Public Process.SHELL_UID was added at API 29.
        const val TAG = "SupervisorCoordinator"
        val LIVE_CONTAINER_STATES = listOf(
            ContainerInfo.STATE_CREATING,
            ContainerInfo.STATE_CREATED,
            ContainerInfo.STATE_RUNNING,
            ContainerInfo.STATE_PAUSED,
        )
    }
}
