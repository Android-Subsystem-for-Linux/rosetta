/*
 * SupervisorService.kt —— 进程树的根,唯一 FGS。
 *
 * 职责(:supervisor 进程):
 *   - Kotlin:binder/framework 接线(WorkerBindings)、
 *     FGS 事务、runsc 门铃接收、对象流驱动(createContainer/认养);
 *   - Go(core/pkg/supervisor):编排决策、容器/worker 台账、SQLite。
 * 它会死:AMS 重启已启动的 sticky FGS;worker 保持内核和子绑定。
 * 重启后 Kotlin 按 RecoverList 逐个重绑+attach 认养,Go 落账。
 */
package com.github.rosetta.workers

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.supervisor.Container
import com.github.rosetta.gobind.supervisor.Supervisor_
import com.github.rosetta.workers.SentrySessionStub.Companion.paramsOf
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.CacheKey
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerInfo
import com.github.rosetta.workers.parcel.WorkerIdentity
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.CompletableDeferred
import org.json.JSONArray
import org.json.JSONObject

class SupervisorService : Service() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var supervisor: Supervisor_? = null

    /* 就绪门(门铃/桥在 supervisor 初始化完成前等待)。 */
    private val readyGate = CompletableDeferred<Unit>()

    internal suspend fun awaitReady() {
        readyGate.await()
    }

    private lateinit var host: WorkerBindings

    override fun onCreate() {
        super.onCreate()
        startFgs()
        host = WorkerBindings(this)
        host.supervisorBinder = rootBinder
        scope.launch {
            try {
                val s = Bind.newSupervisor(dataDir.absolutePath)
                host.supervisor = s
                recover(s)
                supervisor = s
                readyGate.complete(Unit)
                Log.i(TAG, "supervisor 就绪(恢复完成)")
            } catch (t: Throwable) {
                readyGate.completeExceptionally(t)
                Log.e(TAG, "supervisor 启动失败: $t")
            }
        }
    }

    /** 唯一 FGS 的前台事务(通知合并同组)。 */
    private fun startFgs() {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, "rosetta 会话",
                NotificationManager.IMPORTANCE_LOW))
        startForeground(ID, Notification.Builder(this, CHANNEL)
            .setContentTitle("rosetta 会话运行中")
            .setContentText("supervisor")
            .setGroup(GROUP)
            .setSmallIcon(android.R.drawable.stat_notify_more)
            .build())
    }

    /** 认养:先 sentry(rebind+attach+对账),再 executor/gofer——其容器
     * 已被判死的直接收割,不浪费进程拉起。对账规则:身份(回报
     * workerId/containerId 与台账一致)不符 → 死;状态回退(台账
     * running/paused 而回报 created——全新进程的空内核冒充)→ 死;
     * 前向漂移(如台账 created 回报 running)以回报为真相同步。 */
    private fun recover(s: Supervisor_) {
        val entries = JSONArray(s.recoverList())
        host.reserveRecovered(entries)
        for (i in 0 until entries.length()) {
            val e = entries.getJSONObject(i)
            if (e.getString("role") != SpawnParams.ROLE_SENTRY) continue
            val workerId = e.getString("workerId")
            runCatching {
                val params = paramsOfEntry(e)
                val reference=e.getString("hostBinding")
                check(reference.isNotEmpty()) { "worker 尚未绑定宿主组件" }
                val binding = host.bindWorkerLocal(params, reference)
                val session = s.newSentrySession(params.containerId,params.workerId)
                val state = host.withWatchdog(workerId) {
                    (binding.proxy as ISentry).attach(SentrySessionStub(session, host))
                }
                s.adoptSentry(workerId,state.workerId,state.containerId,
                    state.state.toLong(),state.exitCode.toLong(),state.pid.toLong())
            }.onFailure {
                Log.w(TAG, "认养失败 worker=$workerId: $it")
                host.killWorker(workerId)
                s.markWorkerDead(workerId)
            }
        }
        for (i in 0 until entries.length()) {
            val e = entries.getJSONObject(i)
            if (e.getString("role") == SpawnParams.ROLE_SENTRY) continue
            val workerId = e.getString("workerId")
            if (!s.shouldAdoptWorker(workerId)) {
                host.killWorker(workerId)
                s.markWorkerDead(workerId)
                continue
            }
            runCatching {
                val reference=e.getString("hostBinding")
                check(reference.isNotEmpty()) { "worker 尚未绑定宿主组件" }
                host.bindWorkerLocal(paramsOfEntry(e),reference)
                s.markWorkerRecovered(workerId)
            }.onFailure {
                Log.w(TAG, "认养失败 worker=$workerId: $it")
                host.killWorker(workerId)
                s.markWorkerDead(workerId)
            }
        }
    }

    private fun paramsOfEntry(e: JSONObject) = SpawnParams(
        workerId = e.getString("workerId"),
        role = e.getString("role"),
        containerId = e.optString("containerId"),
        requestId = e.optString("requestId"),
        nativeThreads = e.optInt("nativeThreads"),
        specJson = if (e.isNull("specJson")) null else e.getString("specJson"),
    )

    /* —— 内部对象协议入口(onBind stub 与 runsc 桥共用)—— */

    private fun requireSupervisor(): Supervisor_ =
        supervisor ?: throw IllegalStateException("supervisor 未就绪")

    internal fun createContainerLocal(params: ContainerParams): IContainer {
        val s = requireSupervisor()
        val ticket = s.beginCreateContainer(params.containerId, params.specJson)
        val spawn = paramsOf(ticket)
        try {
            val binding = host.bindWorkerLocal(spawn)
            val session = s.newSentrySession(params.containerId,spawn.workerId)
            val state = host.withWatchdog(spawn.workerId) {
                (binding.proxy as ISentry).attach(SentrySessionStub(session, host))
            }
            s.markWorkerPid(spawn.workerId, state.pid.toLong())
            s.markWorkerRecovered(spawn.workerId)
            val container = s.finishCreateContainer(params.containerId, spawn.workerId)
            return ContainerStub(container, binding)
        } catch (t: Throwable) {
            host.killWorker(spawn.workerId)
            s.abortCreateContainer(params.containerId)
            throw t
        }
    }

    internal fun getContainerLocal(containerId: String): IContainer? {
        val s = supervisor ?: return null
        val container = s.getContainer(containerId) ?: return null
        val state = JSONObject(container.state())
        val binding = host.bindingByWorkerId(state.optString("sentryWorkerId"))
            ?: return null
        return ContainerStub(container, binding)
    }

    internal fun listContainersLocal(): List<ContainerInfo> {
        val arr = JSONArray(requireSupervisor().listContainers())
        return (0 until arr.length()).map { i ->
            val o = arr.getJSONObject(i)
            ContainerInfo(
                containerId = o.getString("containerId"),
                state = o.getInt("state"),
                exitCode = o.getInt("exitCode"),
                sentryWorkerId = o.optString("sentryWorkerId").takeIf { it.isNotEmpty() },
            )
        }
    }

    /* exported=true 的代价:任意应用都能 bind 本服务。AIDL 入口按 uid
     * 白名单扎口(self/shell/root);进程内直接调用时 getCallingUid 退
     * 化为本进程 uid,天然放行。门铃(onStartCommand)无法取调用方
     * uid,由一次性 token 绑定门铃与 TCP 会话(残余风险:本机应用可
     * 伪造自备 token 的门铃驱动会话——平台语义下无更紧的口,记录在案)。 */
    private fun requireAllowedUid() {
        val uid = Binder.getCallingUid()
        if (uid != Process.myUid() && uid != Process.SHELL_UID && uid != 0) {
            throw SecurityException("rosetta: uid $uid 不在允许名单")
        }
    }

    /** UI/runsc 桥的对象入口(ISupervisor 对象协议)。 */
    override fun onBind(intent: Intent?): IBinder = rootBinder

    private val rootBinder = object : ISupervisor.Stub() {
        override fun registerSystem(identity: WorkerIdentity, system: ISystem) =
            host.registerIdentity("system", identity, system.asBinder())

        override fun registerSandbox(identity: WorkerIdentity, sandbox: ISandbox) =
            host.registerIdentity("sandbox", identity, sandbox.asBinder())

        override fun openCacheRead(key: CacheKey): ParcelFileDescriptor? {
            val fd = host.supervisor.openCacheRead(Binder.getCallingUid().toLong(), Binder.getCallingPid().toLong(), key.token())
            return if (fd < 0) null else ParcelFileDescriptor.adoptFd(fd.toInt())
        }

        override fun openCacheWrite(key: CacheKey): ParcelFileDescriptor? {
            val fd = host.supervisor.openCacheWrite(Binder.getCallingUid().toLong(), Binder.getCallingPid().toLong(), key.token())
            return if (fd < 0) null else ParcelFileDescriptor.adoptFd(fd.toInt())
        }


        override fun createContainer(params: ContainerParams): IContainer {
            requireAllowedUid()
            return createContainerLocal(params)
        }

        override fun getContainer(containerId: String): IContainer? {
            requireAllowedUid()
            return getContainerLocal(containerId)
        }

        override fun listContainers(): MutableList<ContainerInfo> {
            requireAllowedUid()
            return listContainersLocal().toMutableList()
        }

        override fun listWorkers(): MutableList<WorkerInfo> {
            requireAllowedUid()
            val arr = JSONArray(requireSupervisor().listWorkers())
            return (0 until arr.length()).mapTo(mutableListOf()) { i ->
                val o = arr.getJSONObject(i)
                WorkerInfo(
                    workerId = o.getString("workerId"),
                    slot = host.slotOf(o.getString("workerId")),
                    role = o.getString("role"),
                    containerId = o.optString("containerId").takeIf { it.isNotEmpty() },
                    pid = o.getInt("pid"),
                    state = o.getInt("state"),
                    uid = o.getInt("uid"),
                    instanceId = o.getString("instanceId"),
                    processKind = o.getString("processKind"),

                )
            }
        }

        override fun killWorker(workerId: String) {
            requireAllowedUid()
            val s = requireSupervisor()
            host.killWorker(workerId)
            s.markWorkerDead(workerId)
        }

        override fun version(): Int {
            requireAllowedUid()
            return requireSupervisor().version().toInt()
        }
    }

    /** runsc 门铃:`am start-foreground-service` 的 extras 落点;
     * 回拨 runsc 的 127.0.0.1:port,轻量帧握手(token 校验)。 */
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val port = intent?.getIntExtra(EXTRA_EDGE_PORT, 0) ?: 0
        val token = intent?.getStringExtra(EXTRA_EDGE_TOKEN)
        if (port > 0 && !token.isNullOrEmpty()) {
            Log.i(TAG, "runsc 门铃: port=$port")
            RunscBridge(this, port, token).attach(scope)
        }
        // 系统重启既有 sticky FGS 不受后台新启动限制。不要重投旧门铃:
        // 客户端连接已经断开;null intent 只恢复台账及原 worker。
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        if (::host.isInitialized) host.close()
        super.onDestroy()
        /* 不杀进程:supervisor 可被 AMS 销毁重建(doorbell/拉起再开),
         * 自杀只会放大在途会话的死亡面。状态在 SQLite,重启即恢复。 */
    }

    /** IContainer 的 Kotlin stub:Go 容器对象(台账/监听)+
     * worker binding(操作转发),事件经 Go 回调扇出到 binder 监听者。 */
    private inner class ContainerStub(
        private val container: Container,
        private val binding: WorkerBindings.Binding,
    ) : IContainer.Stub() {
        private val listeners = CopyOnWriteArrayList<IContainerListener>()

        init {
            container.addExitListener { code ->
                listeners.forEach { l -> runCatching { l.onExit(code.toInt()) } }
            }
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) {
            requireAllowedUid()
            (binding.proxy as ISentry).start(stdio)
            container.markRunning()
        }

        override fun pause() {
            requireAllowedUid()
            (binding.proxy as ISentry).pause()
            container.markPaused()
        }

        override fun resume() {
            requireAllowedUid()
            (binding.proxy as ISentry).resume()
            container.markRunning()
        }

        override fun signal(signo: Int, all: Boolean) {
            requireAllowedUid()
            (binding.proxy as ISentry).signal(signo, all)
        }

        override fun state(): ContainerInfo {
            requireAllowedUid()
            val o = JSONObject(container.state())
            return ContainerInfo(
                containerId = o.getString("containerId"),
                state = o.getInt("state"),
                exitCode = o.getInt("exitCode"),
                sentryWorkerId = o.optString("sentryWorkerId").takeIf { it.isNotEmpty() },
            )
        }

        /* exec 会话宿主在 sentry——binder 对象直接透传(对象协议)。 */
        override fun exec(argv: Array<String>, stdio: Array<ParcelFileDescriptor?>): IExecSession {
            requireAllowedUid()
            return (binding.proxy as ISentry).exec(argv, stdio)
        }

        override fun delete() {
            requireAllowedUid()
            runCatching { host.withWatchdog(binding.workerId, 5_000) { (binding.proxy as ISentry).stop() } }
            /* 收割同容器全部 worker:gofer 随 sentry 连接断开自终,
             * executor 解绑后由 AMS 与自终结合同收场。 */
            val s = requireSupervisor()
            val arr = JSONArray(s.listWorkers())
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                if (o.optString("containerId") == container.id()) {
                    host.killWorker(o.getString("workerId"))
                    s.markWorkerDead(o.getString("workerId"))
                }
            }
            host.killWorker(binding.workerId)
            container.delete()
        }

        override fun addListener(l: IContainerListener) {
            requireAllowedUid()
            listeners.add(l)
        }

        override fun removeListener(l: IContainerListener) {
            requireAllowedUid()
            listeners.remove(l)
        }
    }

    companion object {
        private const val TAG = "SupervisorService"
        private const val ID = 0x7201
        private const val CHANNEL = "rosetta.session"
        private const val GROUP = "rosetta.session.group"
        const val EXTRA_EDGE_PORT = "rosetta.edge.port"
        const val EXTRA_EDGE_TOKEN = "rosetta.edge.token"
    }
}
