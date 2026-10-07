package com.github.rosetta.workers

import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.workers.parcel.AttachResult
import com.github.rosetta.workers.parcel.GoferRuntimeConfig
import com.github.rosetta.workers.parcel.ExecutorConfig
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerIdentity
import com.github.rosetta.workers.parcel.WorkerLease
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import kotlin.time.Duration.Companion.milliseconds

/** 组件/AMS/Binder 属于 Kotlin。业务身份和不可变实例登记落 Kotlin/Room 台账。 */
class WorkerBindings(private val context: Context) {
    @Volatile lateinit var supervisor: SupervisorCoordinator

    internal class Placement(val kind: String, val slot: Int, val component: Class<out Service>)
    internal sealed interface Endpoint {
        val binder: IBinder
        fun stop()
    }
    internal class SentryEndpoint(val service: ISentry) : Endpoint {
        override val binder: IBinder get() = service.asBinder()
        override fun stop() = service.stop()
    }
    internal class GoferEndpoint(val service: IGofer) : Endpoint {
        override val binder: IBinder get() = service.asBinder()
        override fun stop() = service.stop()
    }
    internal class SandboxEndpoint(val service: ISandbox) : Endpoint {
        override val binder: IBinder get() = service.asBinder()
        override fun stop() = service.detach()
    }
    class Binding internal constructor(val conn: ServiceConnection, internal val endpoint: Endpoint,
        val params: SpawnParams, internal val placement: Placement,
        val identity: WorkerIdentity) {
        val workerId get() = params.workerId
        val slot get() = placement.slot
        val pid get() = identity.pid
        val binder get() = endpoint.binder
        fun sentry(): ISentry = (endpoint as SentryEndpoint).service
        fun gofer(): IGofer = (endpoint as GoferEndpoint).service
        fun sandbox(): ISandbox = (endpoint as SandboxEndpoint).service
    }
    private class Pending(val params: SpawnParams, val placement: Placement,
        val connection: ServiceConnection) {
        val cancelled = AtomicBoolean(false)
        val retiring = AtomicBoolean(false)
        val binder = AtomicReference<IBinder?>(null)
    }

    private val components = buildList {
        repeat(SystemServiceGroup.Count) { add(Placement("system", it, SystemServiceGroup.of(it))) }
        repeat(SandboxServiceGroup.Count) { add(Placement("sandbox", it, SandboxServiceGroup.of(it))) }
    }
    private val byComponent = components.associateBy { it.component.name }
    private val placements = ConcurrentHashMap<String, Placement>()
    private val reservations = mutableMapOf<String, String>()
    private val reservationLock = Any()
    private val recovered = ConcurrentHashMap<String, WorkerIdentity>()
    private val pending = ConcurrentHashMap<String, Pending>()
    private val bindings = ConcurrentHashMap<String, Binding>()
    private val retiring = ConcurrentHashMap<String, Binding>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val connThread = HandlerThread("supervisor-host").apply { start() }
    private val handler = Handler(connThread.looper)

    fun bindingByWorkerId(workerId: String): Binding? = bindings[workerId]
    fun slotOf(workerId: String): Int = placements[workerId]?.slot ?: -1
    fun leaseOf(binding: Binding, params: SpawnParams) = WorkerLease(binding.binder, binding.placement.component.name, params)

    fun reserveRecovered(entries: List<SupervisorCoordinator.RecoveryEntry>) = synchronized(reservationLock) {
        for (entry in entries) {
            val worker = entry.worker
            if (worker.hostBinding.isEmpty()) continue
            val placement = byComponent[worker.hostBinding] ?: error("未知在役组件 ${worker.hostBinding}")
            check(reservations[worker.hostBinding] == null || reservations[worker.hostBinding] == worker.workerId)
            reservations[worker.hostBinding] = worker.workerId
            placements[worker.workerId] = placement
            recovered[worker.workerId] = WorkerIdentity(worker.workerId, worker.requestId,
                worker.containerId, worker.role, worker.pid, worker.uid, worker.instanceId)
        }
    }

    private fun reserve(params: SpawnParams, existing: String?): Placement = synchronized(reservationLock) {
        val kind = if (params.role == SpawnParams.ROLE_EXECUTOR) "sandbox" else "system"
        val placement = placements[params.workerId] ?: if (!existing.isNullOrEmpty()) {
            byComponent[existing] ?: error("未知宿主组件 $existing")
        } else components.firstOrNull { it.kind == kind && reservations[it.component.name] == null }
            ?: error("$kind 组件已满")
        check(placement.kind == kind) { "角色不能跨进程组" }
        check(reservations[placement.component.name] == null || reservations[placement.component.name] == params.workerId)
        reservations[placement.component.name] = params.workerId
        placements[params.workerId] = placement
        placement
    }

    private fun release(workerId: String) = synchronized(reservationLock) {
        placements.remove(workerId)?.let { placement ->
            if (reservations[placement.component.name] == workerId) reservations.remove(placement.component.name)
        }
        recovered.remove(workerId)
    }

    private fun endpoint(binder: IBinder, role: String): Endpoint = when (role) {
        SpawnParams.ROLE_SENTRY -> SentryEndpoint(ISentry.Stub.asInterface(binder))
        SpawnParams.ROLE_GOFER -> GoferEndpoint(IGofer.Stub.asInterface(binder))
        SpawnParams.ROLE_EXECUTOR -> SandboxEndpoint(ISandbox.Stub.asInterface(binder))
        else -> error("未知 Worker 角色 $role")
    }

    fun bindWorkerLocal(params: SpawnParams, existing: String? = null, expectedBinder: IBinder? = null): Binding = runBlocking {
        bindings[params.workerId]?.let { return@runBlocking it }
        check(existing == null || params.role != SpawnParams.ROLE_EXECUTOR || expectedBinder != null) { "Sandbox 认养必须接续可信 sentry 的原引用" }
        val placement = reserve(params, existing)
        val ready = CompletableDeferred<IBinder>()
        lateinit var attempt: Pending
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                attempt.binder.set(binder)
                if (attempt.cancelled.get()) retirePending(attempt) else ready.complete(binder)
            }
            override fun onServiceDisconnected(name: ComponentName) {
                if (attempt.cancelled.get()) finishPending(attempt)
            }
            override fun onNullBinding(name: ComponentName) { ready.completeExceptionally(IllegalStateException("组件拒绝绑定")) }
            override fun onBindingDied(name: ComponentName) {
                ready.completeExceptionally(IllegalStateException("组件绑定死亡"))
                if (attempt.cancelled.get()) finishPending(attempt)
            }
        }
        attempt = Pending(params, placement, connection)
        check(pending.putIfAbsent(params.workerId, attempt) == null) { "worker 正在绑定" }
        var bound = false
        var created: Binding? = null
        try {
            supervisor.markHostBinding(params.workerId, placement.component.name)
            val intent = Intent(context, placement.component).putExtra(EXTRA_SPAWN_PARAMS, params)
            // 恢复不使用 AUTO_CREATE,不存在的旧实例不能被新进程替代。
            val flags = Context.BIND_IMPORTANT or if (existing.isNullOrEmpty()) Context.BIND_AUTO_CREATE else 0
            bound = context.bindService(intent, connection, flags)
            check(bound) { "bindService 被拒" }
            val binder = withTimeout(15_000.milliseconds) { ready.await() }
            val remote = endpoint(binder, params.role)
            if (expectedBinder != null) check(binder == expectedBinder) { "不能用替代实例认养原进程" }
            val identity = when (remote) {
                is SentryEndpoint -> remote.service.describeProcess()
                is GoferEndpoint -> remote.service.describeProcess()
                is SandboxEndpoint -> WorkerIdentity(params.workerId, params.requestId, params.containerId,
                    params.role, recovered[params.workerId]?.pid ?: 0, -1, params.requestId)
            }
            check(identity.workerId == params.workerId && identity.requestId == params.requestId &&
                identity.containerId == params.containerId && identity.role == params.role) { "启动描述不符" }
            if (placement.kind == "system") {
                check(identity.uid == Process.myUid() && identity.pid > 0)
                recovered[params.workerId]?.let { check(it == identity) { "新进程不能替代原 system 实例" } }
            }
            supervisor.recordWorkerInstance(placement.kind, identity)
            if (remote is GoferEndpoint && existing == null) remote.service.initialize(GoferRuntimeConfig(File(context.dataDir, "databases/rosetta.db").absolutePath))
            val binding = Binding(connection, remote, params, placement, identity)
            created = binding
            bindings[params.workerId] = binding
            binder.linkToDeath({ finishRetirement(binding) }, 0)
            pending.remove(params.workerId, attempt)
            check(binder.isBinderAlive) { "worker 在发布中死亡" }
            binding
        } catch (error: Throwable) {
            supervisor.markWorkerDead(params.workerId)
            if (created != null) killWorker(params.workerId)
            else if (bound) {
                attempt.cancelled.set(true)
                retirePending(attempt)
            } else {
                pending.remove(params.workerId, attempt)
                release(params.workerId)
            }
            throw error
        }
    }

    /** Orphan cleanup grants no identity or running-resource authority. */
    internal fun retireRecoveredWorker(params: SpawnParams, component: String) = runBlocking {
        val placement = placements[params.workerId] ?: return@runBlocking
        check(placement.component.name == component)
        val ready = CompletableDeferred<IBinder>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) { ready.complete(binder) }
            override fun onServiceDisconnected(name: ComponentName) {}
            override fun onNullBinding(name: ComponentName) { ready.completeExceptionally(IllegalStateException("实例不存在")) }
            override fun onBindingDied(name: ComponentName) { ready.completeExceptionally(IllegalStateException("实例已死")) }
        }
        val intent = Intent(context, placement.component).putExtra(EXTRA_SPAWN_PARAMS, params)
        val bound = context.bindService(intent, connection, Context.BIND_IMPORTANT)
        if (!bound) { release(params.workerId); return@runBlocking }
        var binder: IBinder? = null
        val dead = CompletableDeferred<Unit>()
        try {
            binder = withTimeout(5_000.milliseconds) { ready.await() }
            binder.linkToDeath({ dead.complete(Unit) }, 0)
            runCatching { endpoint(binder, params.role).stop() }
        } finally { context.unbindService(connection) }
        if (binder.isBinderAlive) withTimeout(5_000.milliseconds) { dead.await() }
        release(params.workerId)
    }

    private fun finishPending(attempt: Pending) {
        if (attempt.binder.get()?.isBinderAlive == true) return
        if (!pending.remove(attempt.params.workerId, attempt)) return
        runCatching { context.unbindService(attempt.connection) }
        release(attempt.params.workerId)
    }

    private fun retirePending(attempt: Pending) {
        val binder = attempt.binder.get() ?: return // 等系统交付 Binder/死亡事实,不提前复用。
        if (!attempt.retiring.compareAndSet(false, true)) return
        scope.launch {
            runCatching { binder.linkToDeath({ finishPending(attempt) }, 0) }
            runCatching { endpoint(binder, attempt.params.role).stop() }
            runCatching { context.unbindService(attempt.connection) }
            if (!binder.isBinderAlive) finishPending(attempt)
        }
    }

    fun killWorker(workerId: String) {
        pending[workerId]?.let { it.cancelled.set(true); retirePending(it); return }
        val binding = bindings.remove(workerId) ?: retiring[workerId]
        if (binding == null) { supervisor.markWorkerDead(workerId); return }
        retiring[workerId] = binding
        // 先撤销 sentry 持有的 AMS 子绑定;isolated 不依赖跨 UID killProcess。
        runCatching {
            val parent = supervisor.parentWorkerID(workerId)
            (bindings[parent]?.endpoint as? SentryEndpoint)?.service?.releaseChild(workerId)
        }
        runCatching { binding.endpoint.stop() }
        runCatching { context.unbindService(binding.conn) }
        if (binding.placement.kind == "system" && binding.binder.isBinderAlive) Process.killProcess(binding.pid)
        supervisor.markWorkerDead(workerId)
        if (!binding.binder.isBinderAlive) finishRetirement(binding)
        else if (binding.placement.kind == "sandbox") scope.launch {
            delay(3_000)
            if (retiring[workerId] === binding && binding.binder.isBinderAlive) {
                val parent = supervisor.retirementBlocker(workerId)
                if (parent.isNotEmpty()) killWorker(parent)
            }
        }
    }

    /** A dead ledger row is insufficient: retain the actual Binder references
     * until all old producers have terminated, including late pending binds. */
    fun stopContainerWorkers(containerId: String, root: Binding?) = runBlocking {
        withTimeout(20_000.milliseconds) {
            val observed = mutableMapOf<String, IBinder>()
            root?.let { observed[it.workerId] = it.binder }
            (bindings.values + retiring.values).filter { it.params.containerId == containerId }
                .forEach { observed[it.workerId] = it.binder }
            pending.values.filter { it.params.containerId == containerId }.forEach { attempt ->
                attempt.binder.get()?.let { observed[attempt.params.workerId] = it }
            }
            val stopping = mutableSetOf<String>()
            root?.let { scope.launch { killWorker(it.workerId) } }
            while (true) {
                val active = (bindings.values + retiring.values)
                    .filter { it.params.containerId == containerId }
                val starting = pending.values.filter { it.params.containerId == containerId }
                active.forEach { observed[it.workerId] = it.binder }
                starting.forEach { attempt ->
                    attempt.binder.get()?.let { observed[attempt.params.workerId] = it }
                    attempt.cancelled.set(true)
                    retirePending(attempt)
                }
                active.forEach { binding ->
                    if (stopping.add(binding.workerId)) scope.launch { killWorker(binding.workerId) }
                }
                if (starting.isEmpty() && active.none { it.binder.isBinderAlive } &&
                    observed.values.none { it.isBinderAlive }) break
                delay(20)
            }
        }
    }

    private fun finishRetirement(binding: Binding) {
        if (binding.binder.isBinderAlive) return
        val live = bindings.remove(binding.workerId, binding)
        val dead = retiring.remove(binding.workerId, binding)
        if (!live && !dead) return
        supervisor.markWorkerDead(binding.workerId)
        runCatching { context.unbindService(binding.conn) }
        release(binding.workerId)
        handler.post {
            runCatching {
                supervisor.deathPeers(binding.workerId).forEach { killWorker(it) }
            }
        }
    }

    internal fun <T> withWatchdog(workerId: String, timeoutMs: Long = 30_000, block: () -> T): T = runBlocking {
        val job = async(Dispatchers.IO) { block() }
        try { withTimeout(timeoutMs.milliseconds) { job.await() } }
        catch (error: Throwable) { killWorker(workerId); throw error }
    }

    internal fun attachAddressSpace(proxy: ISandbox, config: ExecutorConfig, fds: LongArray): AttachResult {
        require(fds.size == 2)
        val parcels = fds.map { ParcelFileDescriptor.adoptFd(it.toInt()) }
        try { return proxy.attach(config, parcels[0], parcels[1]) }
        finally { parcels.forEach { runCatching { it.close() } } }
    }

    fun close() {
        bindings.values.forEach { runCatching { context.unbindService(it.conn) } }
        retiring.values.forEach { runCatching { context.unbindService(it.conn) } }
        pending.values.forEach { runCatching { context.unbindService(it.connection) } }
        scope.cancel()
        connThread.quitSafely()
    }

    companion object { const val EXTRA_SPAWN_PARAMS = "rosetta.spawn_params" }
}
