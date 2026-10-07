package com.github.rosetta.workers

import android.content.Context
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.SentryRuntimeConfig
import com.github.rosetta.workers.parcel.SentryState
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerIdentity
import com.github.rosetta.workers.parcel.WorkerInfo
import java.io.File
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.withLock
import kotlinx.coroutines.runBlocking

/** Kotlin owns management decisions; Room is the persistent ledger. */
class SupervisorCoordinator(
    private val context: Context,
    private val host: WorkerBindings,
    private val database: RosettaDatabase,
    private val platform: HostPlatform,
) : AutoCloseable {
    private val ledger = database.ledger()
    private val containers = ConcurrentHashMap<String, ContainerBinder>()
    private val random = SecureRandom()

    data class RecoveryEntry(val worker: RosettaDatabase.WorkerRow, val specJson: String?) {
        fun params() = SpawnParams(worker.workerId, worker.role, worker.containerId,
            worker.requestId, worker.nativeThreads, specJson)
    }

    private fun workerId(): String {
        val bytes = ByteArray(8).also(random::nextBytes)
        return "w" + bytes.joinToString("") { "%02x".format(it.toInt() and 255) }
    }

    private fun <T> transaction(action: () -> T): T = database.runInTransaction(java.util.concurrent.Callable(action))
    private fun requireChanged(count: Int) { check(count == 1) { "对象不存在或状态冲突" } }
    private fun requirePublicCaller() {
        val uid = Binder.getCallingUid()
        check(uid == Process.myUid() || uid == Process.SHELL_UID || uid == 0) { "调用者 UID 不允许" }
    }

    fun recoverList(): List<RecoveryEntry> = ledger.workers().filter { it.state != DEAD }.map {
        RecoveryEntry(it, if (it.role == SpawnParams.ROLE_SENTRY) ledger.container(it.containerId)?.specJson else null)
    }

    fun recover() {
        val entries = recoverList()
        host.reserveRecovered(entries)
        val children = mutableMapOf<String, com.github.rosetta.workers.parcel.WorkerLease>()
        for (entry in entries.filter { it.worker.role == SpawnParams.ROLE_SENTRY }) {
            val worker = entry.worker
            runCatching {
                check(worker.hostBinding.isNotEmpty())
                val binding = host.bindWorkerLocal(entry.params(), worker.hostBinding)
                val state = host.withWatchdog(worker.workerId) {
                    binding.sentry().reconnectHost(SentryHostStub(newSentryHost(worker.containerId, worker.workerId), host), platform)
                }
                adoptSentry(worker.workerId, state)
                for (lease in binding.sentry().childBindings()) {
                    val recorded = ledger.worker(lease.params.workerId)
                    check(recorded != null && recorded.parentWorkerId == worker.workerId &&
                        recorded.containerId == worker.containerId && recorded.hostBinding == lease.component &&
                        lease.params == RecoveryEntry(recorded, null).params()) { "子引用不属于已认养 sentry" }
                    children[recorded.workerId] = lease
                }
            }.onFailure { host.killWorker(worker.workerId); markWorkerDead(worker.workerId) }
        }
        for (entry in entries.filter { it.worker.role != SpawnParams.ROLE_SENTRY }) {
            val worker = entry.worker
            val lease = children[worker.workerId]
            val row = ledger.container(worker.containerId)
            if (lease == null || row == null || row.status == ContainerInfo.STATE_STOPPED || !containers.containsKey(row.id)) {
                runCatching { host.retireRecoveredWorker(entry.params(), worker.hostBinding) }
                markWorkerDead(worker.workerId)
                continue
            }
            runCatching {
                host.bindWorkerLocal(entry.params(), worker.hostBinding, lease.shell)
                markWorkerRecovered(worker.workerId)
            }.onFailure { runCatching { host.retireRecoveredWorker(entry.params(), worker.hostBinding) }; markWorkerDead(worker.workerId) }
        }
    }

    private fun adoptSentry(workerId: String, state: SentryState) {
        platform.adoptVerified(state.memoryBackend)
        val row = transaction {
            val worker = requireNotNull(ledger.worker(workerId))
            val container = requireNotNull(ledger.container(worker.containerId))
            check(state.workerId == workerId && state.containerId == worker.containerId && container.sentryWorkerId == workerId)
            check(state.state in ContainerInfo.STATE_CREATED..ContainerInfo.STATE_STOPPED)
            check(!(container.status == ContainerInfo.STATE_STOPPED && state.state != ContainerInfo.STATE_STOPPED))
            check(!((container.status == ContainerInfo.STATE_RUNNING || container.status == ContainerInfo.STATE_PAUSED) && state.state == ContainerInfo.STATE_CREATED))
            requireChanged(ledger.recoveredState(container.id, workerId, state.state, state.exitCode))
            requireChanged(ledger.workerPid(workerId, state.pid))
            requireChanged(ledger.workerState(workerId, READY))
            requireNotNull(ledger.container(container.id))
        }
        containers[row.id] = ContainerBinder(row.id, row.sentryWorkerId).also {
            if (row.status == ContainerInfo.STATE_STOPPED) it.notifyExit(row.exitCode)
        }
    }

    fun createContainer(params: ContainerParams): IContainer {
        requirePublicCaller()
        require(params.containerId.isNotEmpty() && params.specJson.isNotEmpty())
        val id = workerId()
        val spawn = SpawnParams(id, SpawnParams.ROLE_SENTRY, params.containerId, id, 0, params.specJson)
        transaction {
            check(ledger.container(params.containerId) == null) { "容器已存在" }
            ledger.insertContainer(RosettaDatabase.ContainerRow(params.containerId, params.specJson, sentryWorkerId = id))
            ledger.insertWorker(RosettaDatabase.WorkerRow(id, role = spawn.role, containerId = params.containerId,
                parentWorkerId = id, requestId = id))
        }
        // Publish one endpoint for this launch before any binding can expose it.
        // getContainer and the creator must share deletion/listener state.
        val container = ContainerBinder(params.containerId, id)
        containers[params.containerId] = container
        try {
            val binding = host.bindWorkerLocal(spawn)
            val state = host.withWatchdog(id) {
                binding.sentry().initialize(runtimeConfig(), SentryHostStub(newSentryHost(params.containerId, id), host), platform)
            }
            transaction {
                requireChanged(ledger.workerPid(id, state.pid))
                requireChanged(ledger.workerState(id, READY))
                requireChanged(ledger.containerState(params.containerId, id, listOf(ContainerInfo.STATE_CREATING), ContainerInfo.STATE_CREATED, 0))
            }
            return container
        } catch (error: Throwable) {
            host.killWorker(id)
            ledger.deleteContainer(params.containerId, id)
            containers.remove(params.containerId, container)
            throw error
        }
    }

    fun getContainer(id: String): IContainer? {
        requirePublicCaller()
        val row = ledger.container(id) ?: return null
        if (row.status != ContainerInfo.STATE_STOPPED && host.bindingByWorkerId(row.sentryWorkerId) == null) return null
        return containers.compute(id) { _, previous ->
            if (previous?.owner == row.sentryWorkerId) previous else ContainerBinder(id, row.sentryWorkerId)
        }
    }

    fun listContainers(): List<ContainerInfo> {
        requirePublicCaller()
        return ledger.containers().map { ContainerInfo(it.id, it.status, it.exitCode, it.sentryWorkerId.ifEmpty { null }) }
    }

    fun listWorkers(): List<WorkerInfo> {
        requirePublicCaller()
        return ledger.workers().map { WorkerInfo(it.workerId, host.slotOf(it.workerId), it.role,
            it.containerId.ifEmpty { null }, it.pid, it.state, it.uid, it.instanceId, it.processKind) }
    }

    fun killWorker(id: String) { requirePublicCaller(); host.killWorker(id); markWorkerDead(id) }

    private fun runtimeConfig(): SentryRuntimeConfig = SentryRuntimeConfig(context.cacheDir.absolutePath,
        File(context.dataDir, "databases/rosetta.db").absolutePath, platform.currentBackend)

    fun newSentryHost(containerId: String, workerId: String) = SentryHost(containerId, workerId)

    inner class SentryHost(private val containerId: String, private val owner: String) {
        fun authorizeCaller(uid: Int, pid: Int): Boolean = ledger.worker(owner)?.let {
            it.state != DEAD && it.processKind == "system" && it.instanceId.isNotEmpty() && it.uid == uid && it.pid == pid
        } == true

        private fun spawn(role: String, threads: Int): SpawnParams = transaction {
            val parent = requireNotNull(ledger.container(containerId))
            check(parent.sentryWorkerId == owner && parent.status != ContainerInfo.STATE_STOPPED)
            val id = workerId()
            ledger.insertWorker(RosettaDatabase.WorkerRow(id, role = role, containerId = containerId,
                parentWorkerId = owner, requestId = id, nativeThreads = threads))
            SpawnParams(id, role, containerId, id, threads, null)
        }
        fun beginSpawnAddressSpace() = spawn(SpawnParams.ROLE_EXECUTOR, Runtime.getRuntime().availableProcessors().coerceIn(2, 16))
        fun beginSpawnGofer() = spawn(SpawnParams.ROLE_GOFER, 0)

        fun commitCapacity(capacity: Long): Long = transaction {
            require(capacity > 0)
            ledger.setInitialCapacity(containerId, owner, capacity)
            val row = requireNotNull(ledger.container(containerId))
            check(row.sentryWorkerId == owner && row.status != ContainerInfo.STATE_STOPPED && row.logicalCapacity > 0)
            check(capacity >= row.logicalCapacity) { "executor 容量低于已有承诺" }
            row.logicalCapacity
        }

        fun markWorkerPid(id: String, pid: Int) {
            check(ledger.worker(id)?.parentWorkerId == owner)
            this@SupervisorCoordinator.markWorkerPid(id, pid)
        }

        fun containerExited(code: Int) {
            if (ledger.containerState(containerId, owner, listOf(0, 1, 2, 3), ContainerInfo.STATE_STOPPED, code) == 1) {
                containers[containerId]?.takeIf { it.owner == owner }?.notifyExit(code)
            }
        }
    }

    fun markWorkerRecovered(id: String) = requireChanged(ledger.workerState(id, READY))
    fun markWorkerPid(id: String, pid: Int) { require(pid > 0); requireChanged(ledger.workerPid(id, pid)) }
    fun markHostBinding(id: String, binding: String) { require(binding.isNotEmpty()); requireChanged(ledger.hostBinding(id, binding)) }
    fun parentWorkerID(id: String): String = ledger.worker(id)?.parentWorkerId.orEmpty()
    fun retirementBlocker(id: String): String {
        val worker = ledger.worker(id) ?: return ""
        if (worker.role != SpawnParams.ROLE_EXECUTOR || worker.state != DEAD) return ""
        return ledger.worker(worker.parentWorkerId)?.takeIf { it.role == SpawnParams.ROLE_SENTRY && it.state != DEAD }?.workerId.orEmpty()
    }
    fun deathPeers(id: String): List<String> {
        val worker = ledger.worker(id) ?: return emptyList()
        if (worker.role != SpawnParams.ROLE_SENTRY) return emptyList()
        return ledger.workers().filter { it.workerId != id && it.parentWorkerId == id && it.state != DEAD }.map { it.workerId }
    }

    fun recordWorkerInstance(kind: String, identity: WorkerIdentity) {
        if (kind == "system") require(identity.uid == Process.myUid() && identity.pid > 0 && identity.instanceId.length == 36)
        else require(identity.uid == -1 && identity.instanceId == identity.requestId)
        val expected = if (identity.role == SpawnParams.ROLE_EXECUTOR) "sandbox" else "system"
        check(kind == expected && identity.role in listOf(SpawnParams.ROLE_EXECUTOR, SpawnParams.ROLE_SENTRY, SpawnParams.ROLE_GOFER))
        requireChanged(ledger.identity(identity.workerId, identity.requestId, identity.containerId, identity.role,
            identity.instanceId, kind, identity.uid, identity.pid))
    }

    fun markWorkerDead(id: String) {
        val exit = transaction {
            val worker = ledger.worker(id) ?: return@transaction null
            if (worker.state == DEAD) return@transaction null
            ledger.workerState(id, DEAD)
            if (worker.role != SpawnParams.ROLE_SENTRY) return@transaction null
            val row = ledger.container(worker.containerId) ?: return@transaction null
            if (row.sentryWorkerId != id) return@transaction null
            ledger.containerState(row.id, id, listOf(0, 1, 2, 3), ContainerInfo.STATE_STOPPED, 137)
            requireNotNull(ledger.container(row.id))
        }
        exit?.let { containers[it.id]?.takeIf { c -> c.owner == id }?.notifyExit(it.exitCode) }
    }

    private inner class ContainerBinder(val id: String, val owner: String) : IContainer.Stub() {
        private val lock = Any()
        // Exit notification can run while deletion waits for Worker death.
        // Keep deletion serialization independent of the listener lock.
        private val deletionLock = ReentrantLock()
        private val listeners = mutableListOf<IContainerListener>()
        private var exited: Int? = null
        @Volatile private var deleted = false
        private fun row(): RosettaDatabase.ContainerRow = requireNotNull(ledger.container(id)?.takeIf { it.sentryWorkerId == owner && !deleted }) { "容器已销毁" }
        private fun sentry(): ISentry = host.bindingByWorkerId(owner)?.sentry() ?: error("容器执行进程已退出")
        fun notifyExit(code: Int) {
            val targets = synchronized(lock) {
                if (exited != null) return
                exited = code
                listeners.toList().also { listeners.clear() }
            }
            targets.forEach { runCatching { it.onExit(code) } }
        }
        override fun start(stdio: Array<ParcelFileDescriptor?>) {
            requirePublicCaller(); row(); sentry().start(stdio)
            requireChanged(ledger.containerState(id, owner, listOf(ContainerInfo.STATE_CREATED, ContainerInfo.STATE_PAUSED), ContainerInfo.STATE_RUNNING, 0))
        }
        override fun pause() {
            requirePublicCaller(); row(); sentry().pause()
            requireChanged(ledger.containerState(id, owner, listOf(ContainerInfo.STATE_RUNNING), ContainerInfo.STATE_PAUSED, 0))
        }
        override fun resume() {
            requirePublicCaller(); row(); sentry().resume()
            requireChanged(ledger.containerState(id, owner, listOf(ContainerInfo.STATE_PAUSED), ContainerInfo.STATE_RUNNING, 0))
        }
        override fun signal(signo: Int, all: Boolean) { requirePublicCaller(); row(); sentry().signal(signo, all) }
        override fun state(): ContainerInfo { requirePublicCaller(); val r = row(); return ContainerInfo(r.id, r.status, r.exitCode, r.sentryWorkerId.ifEmpty { null }) }
        override fun exec(argv: Array<String>, stdio: Array<ParcelFileDescriptor?>): IExecSession {
            requirePublicCaller(); row(); return sentry().exec(argv, stdio)
        }
        override fun delete() {
            requirePublicCaller()
            deletionLock.withLock {
                if (deleted) return@withLock
                row()
                host.stopContainerWorkers(id, host.bindingByWorkerId(owner))
                runBlocking { database.removeCachePartition(id) }
                val hash = MessageDigest.getInstance("SHA-256").digest(id.toByteArray(Charsets.UTF_8)).joinToString("") { "%02x".format(it.toInt() and 255) }
                val directory = File(context.cacheDir, "native-cache/$hash")
                check(!directory.exists() || directory.deleteRecursively()) { "缓存目录删除失败" }
                requireChanged(ledger.deleteContainer(id, owner))
                deleted = true
                containers.remove(id, this)
            }
        }
        override fun addListener(listener: IContainerListener) {
            requirePublicCaller()
            val r = row()
            if (r.status == ContainerInfo.STATE_STOPPED) notifyExit(r.exitCode)
            val code = synchronized(lock) { exited.also { if (it == null) listeners.add(listener) } }
            code?.let { runCatching { listener.onExit(it) } }
        }
        override fun removeListener(listener: IContainerListener) { requirePublicCaller(); synchronized(lock) { listeners.remove(listener) } }
    }

    override fun close() { database.close() }

    companion object {
        private const val READY = 1
        private const val DEAD = 2
    }
}
