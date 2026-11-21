package com.github.rosetta.workers

import android.content.Context
import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.proto.hosted.ContainerStats
import com.github.rosetta.proto.hosted.CpuFeatures
import com.github.rosetta.proto.hosted.ExecRequest
import com.github.rosetta.proto.hosted.ExecutorBootstrap
import com.github.rosetta.proto.hosted.MemoryUsage
import com.github.rosetta.proto.hosted.ProcessList
import com.github.rosetta.proto.hosted.ProfileRequest
import com.github.rosetta.proto.hosted.SyscallCompatibility
import com.github.rosetta.workers.parcel.AssetFileResult
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.ContainerState
import com.github.rosetta.workers.parcel.ExecutorBinding
import com.github.rosetta.workers.parcel.ExecutorUsage
import com.github.rosetta.workers.parcel.ParcelProtobufMessage
import com.github.rosetta.workers.parcel.ProcessState
import com.github.rosetta.workers.parcel.SharedByteStream
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerInfo
import com.github.rosetta.workers.parcel.WorkerLaunch
import java.io.IOException
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.decodeFromJsonElement
import kotlinx.serialization.json.jsonObject

/** Container business uses the generic Worker lifecycle without owning role registration. */
class SupervisorCoordinator(
    private val context: Context,
    private val workers: WorkerManager,
    private val database: SupervisorDatabase,
    parentScope: CoroutineScope,
    private val dispatcher: CoroutineDispatcher = Dispatchers.IO,
) : AutoCloseable {
    private val store = database.workerStore(context)
    private val containerDao = database.containers()
    private val sentries = database.sentries()
    private val executors = database.executors()
    private val scope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job) + dispatcher,
    )
    private val containers = ConcurrentHashMap<String, ContainerBinder>()
    private val factories = RoleFactoryRegistry.getInstance(context)
    private val sentryFactory = factories.get(SentryRole.Factory::class.java)
    private val executorFactory = factories.get(ExecutorRole.Factory::class.java)

    init {
        workers.onDeath = ::workerDied
    }

    private fun changed(count: Int) {
        check(count == 1) { "Container disappeared or state conflicted" }
    }
    private fun <Result> fromBinder(action: suspend () -> Result): Result {
        SupervisorService.checkCaller()
        return runBlocking(scope.coroutineContext) { action() }
    }
    private suspend fun <Result> transaction(action: suspend () -> Result): Result =
        database.transaction(action)

    suspend fun recover() {
        val claimed = mutableSetOf<WorkerId>()
        for (record in store.all()) {
            val association = sentries.get(record.id) ?: continue
            if (record.state == ProcessState.READY) {
                runCatching { adoptSentry(record, association.containerId) }
                    .onSuccess { claimed.addAll(it) }
                    .onFailure { error ->
                        currentCoroutineContext().ensureActive()
                        Log.w(TAG, "Container adoption failed: ${record.id.value}", error)
                        stopOwned(record.id)
                    }
            } else {
                stopOwned(record.id)
            }
        }
        store.all().filter { it.id !in claimed }.forEach { workers.retireOrphan(it) }
    }

    private suspend fun adoptSentry(
        record: WorkerStore.Record,
        containerId: String,
    ): Set<WorkerId> {
        workers.connect(record.launch, true)
        val row = requireNotNull(containerDao.get(containerId))
        val state = workers.call(record.id, sentryFactory) {
            it.reconnectHost(SentryHostStub(SentryHost(row.id, record.id), scope))
        }
        check(row.status != ContainerInfo.STATE_STOPPED || state.state == row.status)
        transaction {
            changed(containerDao.recover(row.id, record.id, state.state, state.exitCode))
            if (state.logicalCapacity > 0) {
                containerDao.initialCapacity(row.id, record.id, state.logicalCapacity)
                check(containerDao.get(row.id)?.logicalCapacity == state.logicalCapacity)
            }
        }
        workers.ready(record.id)
        val container = ContainerBinder(row.id, record.id)
        containers[row.id] = container
        if (state.state == ContainerInfo.STATE_STOPPED) container.notifyExit(state.exitCode)
        val claimed = mutableSetOf(record.id)
        val children = workers.call(record.id, sentryFactory) { it.children() }
        children.executors.forEach { child ->
            val value = child.binding
            check(executors.get(value.id)?.ownerSentryId == record.id)
            val recordOfChild = requireNotNull(store.get(value.id))
            if (child.usage == ExecutorUsage.RETIRING ||
                recordOfChild.state == ProcessState.STOPPING
            ) {
                stopWorker(value.id)
            } else {
                workers.adopt(value.worker)
                claimed.add(value.id)
            }
        }
        return claimed
    }

    suspend fun createContainer(params: ContainerParams): IContainer {
        require(params.containerId.isNotEmpty() && params.specJson.isNotEmpty())
        require(params.bundlePath == null || params.bundlePath.startsWith('/')) {
            "Container ${params.containerId} bundle path is not absolute: ${params.bundlePath}"
        }
        val launch = WorkerLaunch(
            WorkerId(UUID.randomUUID().toString()),
            sentryFactory.key,
            SentryRole.Arguments(params.containerId, params.specJson),
        )
        reserveWithPressure {
            transaction {
                check(containerDao.get(params.containerId) == null) { "Container already exists" }
                containerDao.insert(
                    SupervisorDatabase.ContainerRow(
                        params.containerId,
                        params.specJson,
                        params.bundlePath,
                    ),
                )
                workers.reserve(launch)
                sentries.insert(SupervisorDatabase.SentryRow(launch.id, params.containerId))
            }
        }
        val container = ContainerBinder(params.containerId, launch.id)
        containers[params.containerId] = container
        var initialized = false
        try {
            workers.connect(launch)
            workers.call(launch.id, sentryFactory) {
                it.initialize(
                    SentryHostStub(SentryHost(params.containerId, launch.id), scope),
                )
            }
            workers.ready(launch.id)
            changed(
                containerDao.state(
                    params.containerId,
                    launch.id,
                    listOf(ContainerInfo.STATE_CREATING),
                    ContainerInfo.STATE_CREATED,
                    0,
                ),
            )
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
        val row = containerDao.get(id) ?: return null
        val owner = sentries.forContainer(id)?.id
        if (row.status != ContainerInfo.STATE_STOPPED &&
            (owner == null || workers.endpoint(owner, sentryFactory) == null)
        ) {
            return null
        }
        return containers.compute(id) { _, previous ->
            previous?.takeIf {
                it.owner == owner || row.status == ContainerInfo.STATE_STOPPED
            } ?: ContainerBinder(id, owner)
        }
    }
    suspend fun listContainers(): List<ContainerInfo> = containerDao.all().map {
        ContainerInfo(it.id, it.status, it.exitCode, sentries.forContainer(it.id)?.id)
    }
    suspend fun listWorkers(): List<WorkerInfo> {
        val usage = mutableMapOf<WorkerId, ExecutorUsage>()
        for (record in store.all()) {
            if (sentries.get(record.id) != null && record.state == ProcessState.READY) {
                runCatching {
                    workers.call(record.id, sentryFactory) { it.children().executors }
                }.getOrDefault(emptyList()).forEach {
                    usage[it.binding.id] = it.usage
                }
            }
        }
        return store.all().map { record ->
            val sentry = sentries.get(record.id)
            val owner = executors.get(record.id)?.ownerSentryId
            WorkerInfo(
                record.id, record.launch.role, record.component, record.state,
                sentry?.containerId ?: owner?.let { sentries.get(it)?.containerId },
                owner, record.pid, record.uid, usage[record.id],
            )
        }
    }

    suspend fun stopWorker(id: WorkerId) {
        if (sentries.get(id) != null) {
            stopOwned(id)
            return
        }
        workers.stop(id)
        workers.awaitDeath(id)
    }

    private suspend fun reserveWithPressure(action: suspend () -> Unit) {
        try {
            action()
            return
        } catch (_: WorkerStore.ComponentsExhausted) {}
        for (record in store.all()) {
            if (sentries.get(record.id) != null && record.state == ProcessState.READY) {
                runCatching { workers.call(record.id, sentryFactory) { it.trimIdleExecutors() } }
            }
        }
        withTimeout(COMPONENT_RELEASE_TIMEOUT) {
            while (store.all().count { it.component != null } >= WorkerServiceGroup.Count) {
                delay(COMPONENT_RELEASE_POLL)
            }
        }
        action()
    }

    inner class SentryHost(private val containerId: String, private val owner: WorkerId) {
        suspend fun openAssetProxy(name: String): AssetFileResult =
            SupervisorAssetFiles.open(context, name)

        suspend fun authorizeCaller(uid: Int, pid: Int): Boolean = store.get(owner)?.let {
            it.state != ProcessState.DEAD && it.launch.role == sentryFactory.key &&
                it.uid == uid && it.pid == pid
        } == true

        private suspend fun requireOwner() {
            check(
                sentries.forContainer(containerId)?.id == owner &&
                    containerDao.get(containerId)?.status != ContainerInfo.STATE_STOPPED,
            ) { "Container no longer owns this sentry" }
        }

        suspend fun spawnExecutor(
            resources: ParcelProtobufMessage<ExecutorBootstrap>,
            memory: ParcelFileDescriptor,
            control: ParcelFileDescriptor,
            kill: ParcelFileDescriptor,
        ): ExecutorBinding {
            val launch = WorkerLaunch(
                WorkerId(UUID.randomUUID().toString()),
                executorFactory.key,
                ExecutorRole.Arguments(owner, resources.protobuf().maximumThreads - 1),
            )
            reserveWithPressure {
                transaction {
                    requireOwner()
                    workers.reserve(launch)
                    executors.insert(SupervisorDatabase.ExecutorRow(launch.id, owner))
                }
            }
            var attached = false
            try {
                val connection = workers.connect(launch)
                val endpoint = executorFactory.asInterface(connection.roleEndpoint)
                val ready = workers.call(launch.id, executorFactory) {
                    it.attach(resources, memory, control, kill)
                }.protobuf()
                val capacity = transaction {
                    requireOwner()
                    containerDao.initialCapacity(containerId, owner, ready.capacity)
                    val minimum = requireNotNull(containerDao.get(containerId)).logicalCapacity
                    check(minimum > 0 && ready.capacity >= minimum)
                    minimum
                }
                workers.ready(launch.id)
                val binding = ExecutorBinding(
                    workers.reference(launch.id),
                    endpoint,
                    ParcelProtobufMessage(ready.toBuilder().setCapacity(capacity).build()),
                )
                attached = true
                return binding
            } finally {
                if (!attached) {
                    withContext(NonCancellable) {
                        workers.stop(launch.id)
                        workers.awaitDeath(launch.id)
                    }
                }
            }
        }

        suspend fun containerExited(code: Int) {
            if (containerDao.state(
                    containerId,
                    owner,
                    LIVE_CONTAINER_STATES,
                    ContainerInfo.STATE_STOPPED,
                    code,
                ) == 1
            ) {
                containers[containerId]?.takeIf { it.owner == owner }?.notifyExit(code)
            }
        }
    }

    private suspend fun workerDied(id: WorkerId) {
        val sentry = sentries.get(id) ?: return
        containerDao.state(
            sentry.containerId,
            id,
            LIVE_CONTAINER_STATES,
            ContainerInfo.STATE_STOPPED,
            KILLED_EXIT_CODE,
        )
        containerDao.get(sentry.containerId)?.let {
            containers[sentry.containerId]?.notifyExit(it.exitCode)
        }
        stopChildren(id)
    }

    private suspend fun stopChildren(owner: WorkerId) {
        val children = executors.forSentry(owner).map { it.id }
        for (id in children) {
            workers.stop(id)
        }
        for (id in children) workers.awaitDeath(id)
    }

    private suspend fun stopOwned(owner: WorkerId) {
        runCatching { workers.call(owner, sentryFactory) { it.stop() } }
        stopChildren(owner)
        workers.stop(owner)
        workers.awaitDeath(owner)
        store.get(owner)?.takeIf { it.state == ProcessState.DEAD }?.let {
            store.retire(owner)
        }
    }

    private inner class ContainerBinder(val id: String, val owner: WorkerId?) : IContainer.Stub() {
        private val listenersMutex = Mutex()
        private val deletionMutex = Mutex()
        private val listeners = mutableListOf<IContainerListener>()
        private var exited: Int? = null
        private var deletion: Deferred<Unit>? = null

        @Volatile private var deleted = false

        private suspend fun row(): SupervisorDatabase.ContainerRow {
            check(!deleted && containers[id] === this) { "Container destroyed" }
            val row = requireNotNull(containerDao.get(id))
            checkOwner(sentries.forContainer(id)?.id, row.status)
            return row
        }

        private fun checkOwner(actual: WorkerId?, state: Int) {
            check(actual == owner || (actual == null && state == ContainerInfo.STATE_STOPPED))
        }

        private suspend fun liveOwner(): WorkerId {
            check(row().status != ContainerInfo.STATE_STOPPED) { "Container stopped" }
            return requireNotNull(owner)
        }

        suspend fun notifyExit(code: Int) {
            val targets = listenersMutex.withLock {
                if (exited != null) return
                exited = code
                listeners.toList().also { listeners.clear() }
            }
            targets.forEach { runCatching { it.onExit(code) } }
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) = withStdio(stdio) {
            fromBinder {
                val active = liveOwner()
                workers.call(active, sentryFactory) { it.start(stdio) }
                changed(
                    containerDao.state(
                        id,
                        active,
                        listOf(ContainerInfo.STATE_CREATED, ContainerInfo.STATE_PAUSED),
                        ContainerInfo.STATE_RUNNING,
                        0,
                    ),
                )
            }
        }
        override fun restore(imagePath: String, stdio: Array<ParcelFileDescriptor?>) =
            withStdio(stdio) {
                fromBinder {
                    val active = liveOwner()
                    workers.call(active, sentryFactory) { it.restore(imagePath, stdio) }
                    changed(
                        containerDao.state(
                            id,
                            active,
                            listOf(ContainerInfo.STATE_CREATED),
                            ContainerInfo.STATE_RUNNING,
                            0,
                        ),
                    )
                }
            }

        // A checkpoint without leaveRunning ends init; the exit takes the
        // ordinary containerExited path, so no state changes here.
        override fun checkpoint(imagePath: String, leaveRunning: Boolean) = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.checkpoint(imagePath, leaveRunning) }
        }
        override fun pause() = fromBinder {
            val active = liveOwner()
            workers.call(active, sentryFactory) { it.pause() }
            changed(
                containerDao.state(
                    id,
                    active,
                    listOf(ContainerInfo.STATE_RUNNING),
                    ContainerInfo.STATE_PAUSED,
                    0,
                ),
            )
        }
        override fun resume() = fromBinder {
            val active = liveOwner()
            workers.call(active, sentryFactory) { it.resume() }
            changed(
                containerDao.state(
                    id,
                    active,
                    listOf(ContainerInfo.STATE_PAUSED),
                    ContainerInfo.STATE_RUNNING,
                    0,
                ),
            )
        }
        override fun signal(signo: Int, all: Boolean) = fromBinder {
            if (row().status != ContainerInfo.STATE_STOPPED) {
                workers.call(requireNotNull(owner), sentryFactory) { it.signal(signo, all) }
            }
        }
        override fun state(): ContainerState = fromBinder {
            check(!deleted && containers[id] === this) { "Container destroyed" }
            val record = requireNotNull(containerDao.snapshot(id))
            checkOwner(record.info.sentryId, record.info.state)
            val annotations = Json.parseToJsonElement(record.specJson).jsonObject["annotations"]
                ?.let { Json.decodeFromJsonElement<Map<String, String>?>(it) }.orEmpty()
            ContainerState(record.info, record.sentryPid, record.bundlePath, annotations)
        }
        override fun processes(): ParcelProtobufMessage<ProcessList> = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.processes() }
        }
        override fun memoryUsage(full: Boolean): ParcelProtobufMessage<MemoryUsage> = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.memoryUsage(full) }
        }
        override fun stats(): ParcelProtobufMessage<ContainerStats> = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.stats() }
        }
        override fun readCgroupControl(
            controller: String,
            groupPath: String,
            name: String,
        ): String = fromBinder {
            workers.call(liveOwner(), sentryFactory) {
                it.readCgroupControl(controller, groupPath, name)
            }
        }

        override fun writeCgroupControl(
            controller: String,
            groupPath: String,
            name: String,
            value: String,
        ) = fromBinder {
            workers.call(liveOwner(), sentryFactory) {
                it.writeCgroupControl(controller, groupPath, name, value)
            }
        }

        override fun updatePidsLimit(limit: Long) = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.updatePidsLimit(limit) }
        }

        override fun readFile(path: String, offset: Long, size: Long): SharedByteStream =
            fromBinder {
                workers.call(liveOwner(), sentryFactory) { it.readFile(path, offset, size) }
            }

        override fun dumpStacks(): SharedByteStream =
            fromBinder { workers.call(liveOwner(), sentryFactory) { it.dumpStacks() } }

        override fun profile(request: ParcelProtobufMessage<ProfileRequest>): SharedByteStream =
            fromBinder { workers.call(liveOwner(), sentryFactory) { it.profile(request) } }

        override fun metricMetadata(): SharedByteStream =
            fromBinder { workers.call(liveOwner(), sentryFactory) { it.metricMetadata() } }

        override fun exportMetrics(prefix: String, filter: String): SharedByteStream = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.exportMetrics(prefix, filter) }
        }

        override fun cpuFeatures(): ParcelProtobufMessage<CpuFeatures> = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.cpuFeatures() }
        }

        override fun syscallCompatibility(
            os: String,
            arch: String,
        ): ParcelProtobufMessage<SyscallCompatibility> = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.syscallCompatibility(os, arch) }
        }

        override fun setLogLevel(level: Int) = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.setLogLevel(level) }
        }

        override fun connectLoopbackTcp(port: Int): ParcelFileDescriptor = fromBinder {
            workers.call(liveOwner(), sentryFactory) { it.connectLoopbackTcp(port) }
        }

        override fun exec(
            request: ParcelProtobufMessage<ExecRequest>,
            stdio: Array<ParcelFileDescriptor?>,
        ): IExecSession = withStdio(stdio) {
            fromBinder {
                workers.call(liveOwner(), sentryFactory) { it.exec(request, stdio) }
            }
        }

        private fun <Result> withStdio(
            stdio: Array<ParcelFileDescriptor?>,
            action: () -> Result,
        ): Result = try {
            action()
        } finally {
            // The remote Sentry owns its Binder copies; release this forwarding layer's copies.
            stdio.forEach { file ->
                try {
                    file?.close()
                } catch (error: IOException) {
                    Log.w(TAG, "Failed to close forwarded stdio", error)
                }
            }
        }

        override fun delete() = fromBinder { deleteInternal() }

        suspend fun deleteInternal() {
            val operation = deletionMutex.withLock {
                if (deleted) return
                deletion ?: scope.async(start = CoroutineStart.LAZY) {
                    var removed = false
                    try {
                        performDelete()
                        removed = true
                    } finally {
                        if (!removed) deletionMutex.withLock { deletion = null }
                    }
                }.also { deletion = it }
            }
            operation.start()
            operation.await()
        }

        private suspend fun performDelete() {
            row()
            owner?.let { stopOwned(it) }
            changed(containerDao.delete(id))
            deleted = true
            containers.remove(id, this)
        }

        override fun addListener(listener: IContainerListener) = fromBinder {
            val record = row()
            if (record.status == ContainerInfo.STATE_STOPPED) notifyExit(record.exitCode)
            val code = listenersMutex.withLock {
                exited.also { if (it == null) listeners.add(listener) }
            }
            code?.let { runCatching { listener.onExit(it) } }
            Unit
        }
        override fun removeListener(listener: IContainerListener) = fromBinder {
            listenersMutex.withLock { listeners.remove(listener) }
            Unit
        }
    }

    override fun close() {
        scope.cancel()
        database.close()
    }

    private companion object {
        val COMPONENT_RELEASE_TIMEOUT = 20.seconds
        val COMPONENT_RELEASE_POLL = 20.milliseconds
        const val TAG = "SupervisorCoordinator"
        val KILLED_EXIT_CODE = 128 + OsConstants.SIGKILL
        val LIVE_CONTAINER_STATES = listOf(
            ContainerInfo.STATE_CREATING,
            ContainerInfo.STATE_CREATED,
            ContainerInfo.STATE_RUNNING,
            ContainerInfo.STATE_PAUSED,
        )
    }
}
