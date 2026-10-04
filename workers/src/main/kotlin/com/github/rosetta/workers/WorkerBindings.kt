package com.github.rosetta.workers

import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Binder
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.gobind.supervisor.Supervisor_
import com.github.rosetta.workers.parcel.AttachResult
import com.github.rosetta.workers.parcel.ExecutorConfig
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerIdentity
import com.github.rosetta.workers.parcel.WorkerLease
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
import org.json.JSONArray

/** 组件/AMS/Binder 属于 Kotlin。业务身份和不可变实例登记落 Go 台账。 */
class WorkerBindings(private val context: Context) {
    @Volatile lateinit var supervisor: Supervisor_
    @Volatile lateinit var supervisorBinder: ISupervisor

    internal class Placement(val kind: String, val slot: Int, val component: Class<out Service>)
    internal class Endpoint(val binder: IBinder, val identity: () -> WorkerIdentity,
        val register: (ISupervisor) -> Unit, val role: () -> Any, val stop: () -> Unit)
    class Binding internal constructor(val conn: ServiceConnection, internal val endpoint: Endpoint,
        var proxy: Any, val params: SpawnParams, internal val placement: Placement,
        val identity: WorkerIdentity) {
        val workerId get() = params.workerId
        val slot get() = placement.slot
        val pid get() = identity.pid
        val binder get() = endpoint.binder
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
    private val registered = ConcurrentHashMap<String, WorkerIdentity>()
    private val pending = ConcurrentHashMap<String, Pending>()
    private val bindings = ConcurrentHashMap<String, Binding>()
    private val retiring = ConcurrentHashMap<String, Binding>()
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val connThread = HandlerThread("supervisor-host").apply { start() }
    private val handler = Handler(connThread.looper)

    fun bindingByWorkerId(workerId: String): Binding? = bindings[workerId]
    fun slotOf(workerId: String): Int = placements[workerId]?.slot ?: -1
    fun leaseOf(binding: Binding, params: SpawnParams) = WorkerLease(binding.binder,
        binding.placement.component.name, params, binding.pid, binding.identity.uid, binding.identity.instanceId)

    fun reserveRecovered(entries: JSONArray) = synchronized(reservationLock) {
        for (index in 0 until entries.length()) {
            val e = entries.getJSONObject(index)
            val component = e.optString("hostBinding")
            if (component.isEmpty()) continue
            val placement = byComponent[component] ?: error("未知在役组件 $component")
            val workerId = e.getString("workerId")
            check(reservations[component] == null || reservations[component] == workerId)
            reservations[component] = workerId
            placements[workerId] = placement
            recovered[workerId] = WorkerIdentity(workerId, e.getString("requestId"),
                e.getString("containerId"), e.getString("role"), e.getInt("pid"),
                e.getInt("uid"), e.getString("instanceId"))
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
        registered.remove(workerId)
        recovered.remove(workerId)
    }

    /** 必须由 ISupervisor 入向 Binder 线程直接调用,不能先切协程。 */
    fun registerIdentity(kind: String, identity: WorkerIdentity, binder: IBinder) {
        val uid = Binder.getCallingUid()
        val pid = Binder.getCallingPid()
        val attempt = pending[identity.workerId] ?: error("实例没有待登记的宿主绑定")
        check(attempt.placement.kind == kind && attempt.binder.get() == binder && !attempt.cancelled.get())
        val p = attempt.params
        check(identity.workerId == p.workerId && identity.requestId == p.requestId &&
            identity.containerId == p.containerId && identity.role == p.role)
        check(identity.pid == pid && identity.uid == uid && pid > 0) { "自报身份与 Binder 驱动不符" }
        if (kind == "system") check(uid == Process.myUid())
        else check(uid / 100000 == Process.myUid() / 100000 && uid % 100000 in 90000..99999) {
            "Sandbox 必须具有真实 isolated UID"
        }
        recovered[p.workerId]?.let { check(it == identity) { "不能由新实例认养旧 worker" } }
        supervisor.registerWorkerIdentity(p.workerId, p.requestId, p.containerId, p.role,
            identity.instanceId, kind, uid.toLong(), pid.toLong())
        registered[p.workerId] = identity.copy(uid = uid, pid = pid)
        Log.i("WorkerBindings", "登记 $kind worker=${p.workerId} uid=$uid pid=$pid instance=${identity.instanceId}")
    }

    private fun endpoint(binder: IBinder, kind: String): Endpoint = if (kind == "sandbox") {
        val sandbox = ISandbox.Stub.asInterface(binder)
        Endpoint(binder, sandbox::identity, sandbox::register, { sandbox }, sandbox::detach)
    } else {
        val system = ISystem.Stub.asInterface(binder)
        Endpoint(binder, system::identity, system::register, { system.role() }, system::stop)
    }

    fun bindWorkerLocal(params: SpawnParams, existing: String? = null): Binding = runBlocking {
        bindings[params.workerId]?.let { return@runBlocking it }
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
            val binder = withTimeout(15_000) { ready.await() }
            val remote = endpoint(binder, placement.kind)
            remote.register(supervisorBinder)
            val identity = registered[params.workerId] ?: error("实例未完成驱动身份登记")
            check(remote.identity() == identity)
            val proxy = if (placement.kind == "sandbox") remote.role() else when (params.role) {
                SpawnParams.ROLE_SENTRY -> ISentry.Stub.asInterface(remote.role() as IBinder)
                SpawnParams.ROLE_GOFER -> IGofer.Stub.asInterface(remote.role() as IBinder)
                else -> error("System 未知角色")
            }
            val binding = Binding(connection, remote, proxy, params, placement, identity)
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

    private fun finishPending(attempt: Pending) {
        if (attempt.binder.get()?.isBinderAlive == true) return
        if (!pending.remove(attempt.params.workerId, attempt)) return
        registered[attempt.params.workerId]?.let { supervisor.cacheReaderDied(it.instanceId) }
        runCatching { context.unbindService(attempt.connection) }
        release(attempt.params.workerId)
    }

    private fun retirePending(attempt: Pending) {
        val binder = attempt.binder.get() ?: return // 等系统交付 Binder/死亡事实,不提前复用。
        if (!attempt.retiring.compareAndSet(false, true)) return
        scope.launch {
            runCatching { binder.linkToDeath({ finishPending(attempt) }, 0) }
            runCatching { endpoint(binder, attempt.placement.kind).stop() }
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
            (bindings[parent]?.proxy as? ISentry)?.releaseChild(workerId)
        }
        runCatching { binding.endpoint.stop() }
        runCatching { context.unbindService(binding.conn) }
        if (binding.identity.uid == Process.myUid() && binding.binder.isBinderAlive) Process.killProcess(binding.pid)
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

    private fun finishRetirement(binding: Binding) {
        val live = bindings.remove(binding.workerId, binding)
        val dead = retiring.remove(binding.workerId, binding)
        if (!live && !dead) return
        supervisor.markWorkerDead(binding.workerId)
        supervisor.cacheReaderDied(binding.identity.instanceId)
        runCatching { context.unbindService(binding.conn) }
        release(binding.workerId)
        handler.post {
            runCatching {
                val peers = JSONArray(supervisor.deathPeers(binding.workerId))
                for (index in 0 until peers.length()) killWorker(peers.getString(index))
            }
        }
    }

    internal fun <T> withWatchdog(workerId: String, timeoutMs: Long = 30_000, block: () -> T): T = runBlocking {
        val job = async(Dispatchers.IO) { block() }
        try { withTimeout(timeoutMs) { job.await() } }
        catch (error: Throwable) { killWorker(workerId); throw error }
    }

    internal fun attachAddressSpace(proxy: ISandbox, config: ExecutorConfig, fds: LongArray): AttachResult {
        require(fds.size == 3)
        val parcels = fds.map { ParcelFileDescriptor.adoptFd(it.toInt()) }
        try { return proxy.attach(config, parcels[0], parcels[1], parcels[2]) }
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
