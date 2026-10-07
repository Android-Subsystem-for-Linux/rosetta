/* KSP 为每个槽位生成独立 Service。worker 不 FGS:
 * 全部启动输入经 bind Intent extras(SpawnParams)一次交付;
 * onBind 只读 extras、建 stub、立即返回(线程纪律:so 加载与
 * native init 由首个角色调用驱动——入向调用落在 binder pool
 * 线程,本就非主线程,直接执行,不再过 runBlocking 多付一跳);
 * sentry 在内核存活期持自身绑定以跨越 supervisor 死亡;
 * executor/gofer 由 sentry 持重要绑定。角色终结即回收。 */
package com.github.rosetta.workers

import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Binder
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.gofer.Worker as GoferWorker
import com.github.rosetta.gobind.sentry.Worker as SentryWorker
import com.github.rosetta.workers.parcel.GoferRuntimeConfig
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.MountResult
import com.github.rosetta.workers.parcel.MountSpec
import com.github.rosetta.workers.parcel.SentryRuntimeConfig
import com.github.rosetta.workers.parcel.SentryState
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerIdentity
import go.Seq
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

@RosettaProcess(count = 128, name = "system", isolated = false)
abstract class SystemService : Service() {

    private val instanceId = java.util.UUID.randomUUID().toString()

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var roleBinder: IBinder? = null
    private var startParams: SpawnParams? = null

    /* supervisor 失联通知每轮只记录一次(sentry 角色)。 */
    private val supervisorHold = AtomicBoolean(false)
    private var sentrySelfConnection: ServiceConnection? = null

    override fun onBind(intent: Intent?): IBinder? {
        @Suppress("DEPRECATION")
        val params = intent?.getParcelableExtra<SpawnParams>(WorkerBindings.EXTRA_SPAWN_PARAMS)
            ?: run {
                Log.w(TAG, "onBind 缺 SpawnParams——非 可信宿主来源,拒绝")
                return null
            }
        roleBinder?.let { check(startParams == params) { "活进程不能更换启动描述" }; return it }
        startParams = params
        val identity = WorkerIdentity(params.workerId, params.requestId,
            params.containerId, params.role, Process.myPid(), Process.myUid(), instanceId)
        val binder: IBinder = when (params.role) {
            SpawnParams.ROLE_SENTRY -> SentryStub(params, applicationContext, identity,
                ::selfTerminate, ::onSupervisorLost, ::releaseSupervisorHold)
            SpawnParams.ROLE_GOFER -> GoferStub(params, applicationContext, identity, ::selfTerminate)
            else -> { Log.e(TAG, "未知角色 ${params.role}"); return null }
        }
        roleBinder = binder
        if (params.role == SpawnParams.ROLE_SENTRY) {
            // 先于 supervisor 断开建立服务存活引用。死亡回调里再
            // 建立存活引用会晚于 AMS 已排队的 destroyService。
            val connection = object : ServiceConnection {
                override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {}
                override fun onServiceDisconnected(name: ComponentName?) {}
            }
            val self = Intent(this, javaClass)
                .putExtra(WorkerBindings.EXTRA_SPAWN_PARAMS, params)
            check(bindService(self, connection, Context.BIND_AUTO_CREATE)) { "sentry 自持绑定失败" }
            sentrySelfConnection = connection
        }
        Log.i(TAG, "槽 ${ownSlot()} 装配 role=${params.role} worker=${params.workerId}")
        return binder
    }

    /** Supervisor 由 AMS 重启既有 sticky FGS。sentry 等待原进程认养,
     * 不在死亡回调中另发后台启动请求,避免覆盖系统重启的前台资格。 */
    internal fun onSupervisorLost() {
        if (!supervisorHold.compareAndSet(false, true)) return
        Log.w(TAG, "槽 ${ownSlot()} 感知 supervisor 失联——等待 AMS 重启和认养")
    }

    /** 认养成功后允许记录下一次失联;内核存活期的自身绑定仍保留。 */
    internal fun releaseSupervisorHold() {
        supervisorHold.set(false)
    }

    /** 自终结合同:角色终结(detach/stop/失败)即安静收场。 */
    internal fun selfTerminate() {
        Log.i(TAG, "槽 ${ownSlot()} 自终结合同履行")
        releaseSentrySelfConnection()
        stopSelf()
        scope.cancel()
        Process.killProcess(Process.myPid())
    }

    /** 本实例槽号 = KSP 子类序号(ProcessN → N)。 */
    private fun ownSlot(): Int =
        javaClass.simpleName.removePrefix("Process").toIntOrNull() ?: -1

    private fun releaseSentrySelfConnection() {
        val connection = sentrySelfConnection ?: return
        sentrySelfConnection = null
        runCatching { unbindService(connection) }
    }

    override fun onDestroy() {
        releaseSentrySelfConnection()
        scope.cancel()
        super.onDestroy()
        /* 普通 worker 最后一条绑定解除时自终结。sentry 的自身绑定
         * 在内核存活期保持，终结路径明确解除后同样回收进程。 */
        Process.killProcess(Process.myPid())
    }

    companion object {
        private const val TAG = "SystemService"
    }

    /* —— sentry 角色:initialize=Boot(平台+文件源)或重认养(换 session 回报
     * 真相),start=gofer+内核引导+init —— */

    private class SentryStub(
        private val params: SpawnParams,
        private val appContext: Context,
        private val workerIdentity: WorkerIdentity,
        private val terminate: () -> Unit,
        private val onSupervisorLost: () -> Unit,
        private val releaseSupervisorHold: () -> Unit,
    ) : ISentry.Stub() {
        private val children = SentryChildBindings(appContext)
        private val scope = CoroutineScope(
            SupervisorJob() + Dispatchers.IO)

        @Volatile
        private var worker: SentryWorker? = null

        /* 只通知死亡事实;文件服务故障的业务处置由 Go worker 决定。
         * executor 的死亡走其地址空间的原生哨兵,不在 Kotlin 停整个容器。 */
        private val onGoferDead: () -> Unit = { worker?.peerLost("gofer") }

        private fun requireTrustedCaller() { check(Binder.getCallingUid() == appContext.applicationInfo.uid) }
        override fun describeProcess(): WorkerIdentity = workerIdentity

        @Synchronized
        override fun initialize(bootstrap: SentryRuntimeConfig, host: ISentryHost, platform: IHostPlatform): SentryState {
            requireTrustedCaller()
            check(worker == null) { "sentry 已初始化，恢复请使用 reconnectHost" }
            val adapter = SentryHostBinderAdapter(host, platform, children, onSupervisorLost, onGoferDead)
            /* 首启:gomobile 上下文在此装配(加载 libgojni),随后 Boot。 */
            Seq.setContext(appContext)
            val paramsJson = JSONObject()
                .put("workerId", params.workerId)
                .put("containerId", params.containerId)
                .put("cacheRoot", bootstrap.cacheRoot)
                .put("dbFile", bootstrap.dbFile)
                .put("specJson", params.specJson)
                .put("memoryBackend", bootstrap.memoryBackend)
                .toString()
            val w = Bind.sentryBoot(paramsJson, adapter, adapter.platformProxy)
            worker = w
            scope.launch {
                /* 容器停止/Stop 后履行自终结合同(gomobile 同步等待在 IO 协程)。 */
                w.waitDone()
                children.close()
                terminate()
            }
            return stateOf(w)
        }

        @Synchronized
        override fun reconnectHost(host: ISentryHost, platform: IHostPlatform): SentryState {
            requireTrustedCaller()
            val existing = requireWorker()
            val adapter = SentryHostBinderAdapter(host, platform, children, onSupervisorLost, onGoferDead)
            existing.swapHost(adapter, adapter.platformProxy)
            releaseSupervisorHold()
            return stateOf(existing)
        }

        override fun childBindings(): MutableList<com.github.rosetta.workers.parcel.WorkerLease> {
            requireTrustedCaller()
            return children.snapshot().toMutableList()
        }

        private fun stateOf(w: SentryWorker): SentryState {
            val o = JSONObject(w.state())
            return SentryState(
                state = statusToState(o.getString("status")),
                exitCode = o.getInt("exitCode"),
                workerId = o.getString("workerId"),
                containerId = o.getString("containerId"),
                pid = Process.myPid(),
                memoryBackend = o.getInt("memoryBackend"),
            )
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) {
            /* fd 一 detach 即归 Go 所有(Start 任何路径都 closeFDs);
             * gomobile 是进程内调用,无"投递失败"态,本侧不再触碰。 */
            requireWorker().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }

        override fun pause() {
            requireWorker().pause()
        }

        override fun resume() {
            requireWorker().resume()
        }

        override fun signal(signo: Int, all: Boolean) {
            requireWorker().signal(signo.toLong(), all)
        }

        override fun stop() {
            worker?.stop()
        }

        override fun releaseChild(workerId: String) {
            check(Binder.getCallingUid() == Process.myUid()) { "子绑定解除只接受可信宿主" }
            children.release(workerId)
        }

        override fun state(): SentryState {
            val w = worker
                ?: return SentryState(ContainerInfo.STATE_CREATING, 0, params.workerId, params.containerId)
            return stateOf(w)
        }

        override fun exec(
            argv: Array<String>,
            stdio: Array<ParcelFileDescriptor?>,
        ): IExecSession {
            val processJson = JSONObject()
                .put("user", JSONObject().put("uid", 0).put("gid", 0))
                .put("args", JSONArray(argv.toList()))
                .put("env", JSONArray(listOf("PATH=/bin")))
                .put("cwd", "/")
                .toString()
            val w = requireWorker()
            val session = w.exec(processJson, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
            return object : IExecSession.Stub() {
                override fun signal(signo: Int) {
                    /* 弱保证:进程已退出时 Go 侧报错,直接忽略。 */
                    runCatching { session.signal(signo.toLong()) }
                }

                override fun addListener(l: IExecSessionListener) {
                    session.addExitListener { code -> runCatching { l.onExit(code.toInt()) } }
                }
            }
        }

        private fun requireWorker(): SentryWorker =
            worker ?: throw IllegalStateException("sentry 尚未 attach")

        private fun fdOf(stdio: Array<ParcelFileDescriptor?>, index: Int): Long =
            stdio.getOrNull(index)?.detachFd()?.toLong() ?: -1L

        private fun statusToState(status: String): Int = when (status) {
            "created" -> ContainerInfo.STATE_CREATED
            "running" -> ContainerInfo.STATE_RUNNING
            "paused" -> ContainerInfo.STATE_PAUSED
            "stopped" -> ContainerInfo.STATE_STOPPED
            else -> ContainerInfo.STATE_CREATING
        }
    }

    /* —— gofer 角色:首个 attachMounts 前 Boot(只此一次),连接尽断自终 —— */

    private class GoferStub(
        private val params: SpawnParams,
        private val appContext: Context,
        private val workerIdentity: WorkerIdentity,
        private val terminate: () -> Unit,
    ) : IGofer.Stub() {
        private val scope = CoroutineScope(
            SupervisorJob() + Dispatchers.IO)

        @Volatile
        private var worker: GoferWorker? = null

        /* attachMounts 是一次性握手(挂载表落进内核 VFS,二次交付无意义)。 */
        private val mountsDelivered = AtomicBoolean(false)

        private var bootstrap: GoferRuntimeConfig? = null
        override fun initialize(value: GoferRuntimeConfig) {
            check(Binder.getCallingUid() == appContext.applicationInfo.uid)
            check(bootstrap == null) { "gofer 已初始化" }
            bootstrap = value
        }

        override fun describeProcess(): WorkerIdentity = workerIdentity

        override fun stop() {
            check(Binder.getCallingUid() == appContext.applicationInfo.uid)
            terminate()
        }

        override fun attachMounts(sources: MutableList<MountSpec>): Array<MountResult> {
            check(mountsDelivered.compareAndSet(false, true)) {
                "attachMounts 是一次性握手,重复调用非法"
            }
            val w = bootLocked()
            val specsJson = JSONArray().also { arr ->
                sources.forEach { s ->
                    arr.put(JSONObject().put("path", s.path).put("readOnly", s.readOnly).put("hostUDS", s.hostUDS).put("hostFifo", s.hostFifo))
                }
            }.toString()
            /* 返回的 MountResult.fd 在 transact 写回复时才随内核 dup 进调用方;
             * 本侧副本无法在方法体内关闭(提前关=回复里带死 fd),由 GC 收尾——
             * 每容器一次,量有界。 */
            val reply = JSONArray(w.attachMounts(specsJson))
            return Array(reply.length()) { i ->
                val o = reply.getJSONObject(i)
                MountResult(
                    ParcelFileDescriptor.adoptFd(o.getInt("fd")),
                    o.getBoolean("isFile"),
                )
            }
        }

        @Synchronized
        private fun bootLocked(): GoferWorker {
            worker?.let { return it }
            /* gomobile 上下文在首个角色调用(IO 线程)装配,不占 onBind。 */
            Seq.setContext(appContext)
            val paramsJson = JSONObject()
                .put("containerId", params.containerId)
                .put("dbFile", dbFilePath())
                .toString()
            val w = Bind.goferBoot(paramsJson)
            worker = w
            scope.launch {
                /* 全部 LISAFS 连接断开(sentry 消亡)即履行自终结合同。 */
                w.waitDone()
                terminate()
            }
            return w
        }

        private fun dbFilePath(): String =
            requireNotNull(bootstrap) { "gofer 尚未 initialize" }.dbFile
    }

}
