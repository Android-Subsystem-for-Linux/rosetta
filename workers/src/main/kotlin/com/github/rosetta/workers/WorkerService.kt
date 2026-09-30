/* KSP 为每个槽位生成独立 Service。worker 不 FGS、不自持:
 * 全部启动输入经 bind Intent extras(SpawnParams)一次交付;
 * onBind 只读 extras、建 stub、立即返回(线程纪律:so 加载与
 * native init 由首个角色调用驱动——入向调用落在 binder pool
 * 线程,本就非主线程,直接执行,不再过 runBlocking 多付一跳);
 * 自终结合同:角色终结(detach/stop/连接尽断)即安静收场。 */
package com.github.rosetta.workers

import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.a64shim.attach as shimAttach
import com.github.rosetta.a64shim.detach as shimDetach
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.gofer.Worker as GoferWorker
import com.github.rosetta.gobind.sentry.Worker as SentryWorker
import com.github.rosetta.workers.parcel.AttachResult
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.MountResult
import com.github.rosetta.workers.parcel.MountSpec
import com.github.rosetta.workers.parcel.SentryState
import com.github.rosetta.workers.parcel.SpawnParams
import go.Seq
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

@RosettaProcess(count = 512, name = "worker")
abstract class WorkerService : Service() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var roleBinder: IBinder? = null

    /* supervisor 失联后的自持/拉起只发生一次(sentry 角色)。 */
    private val supervisorHold = AtomicBoolean(false)
    private val pullUpConn = object : ServiceConnection {
        /* 连上即可:supervisor 的 recover 会按台账回绑本 worker。 */
        override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {}
        override fun onServiceDisconnected(name: ComponentName?) {}
    }

    override fun onBind(intent: Intent?): IBinder? {
        roleBinder?.let { return it }
        @Suppress("DEPRECATION")
        val params = intent?.getParcelableExtra<SpawnParams>(SupervisorHost.EXTRA_SPAWN_PARAMS)
            ?: run {
                Log.w(TAG, "onBind 缺 SpawnParams——非 supervisor 来源,拒绝")
                return null
            }
        val binder: IBinder = when (params.role) {
            SpawnParams.ROLE_SENTRY -> SentryStub(
                params, applicationContext, ::selfTerminate,
                ::onSupervisorLost, ::releaseSupervisorHold)
            SpawnParams.ROLE_EXECUTOR -> AddressSpaceStub(params, ::selfTerminate)
            SpawnParams.ROLE_GOFER -> GoferStub(params, applicationContext, ::selfTerminate)
            else -> {
                Log.e(TAG, "未知角色 ${params.role}")
                return null
            }
        }
        roleBinder = binder
        Log.i(TAG, "槽 ${ownSlot()} 装配 role=${params.role} worker=${params.workerId}")
        return binder
    }

    /** supervisor 进程死亡(session binder 死亡回调)时的拉起:
     * 临时自持防 AMS 按绑定尽断回收本进程,再类直 bind 把 supervisor
     * 拉起;它的 recover 会回绑并 attach 认养。后台 startService 在
     * Android 12+ 可能抛——退化为纯 bind 守候。 */
    internal fun onSupervisorLost() {
        if (!supervisorHold.compareAndSet(false, true)) return
        Log.w(TAG, "槽 ${ownSlot()} 感知 supervisor 失联——临时自持并拉起")
        runCatching { startService(Intent(this, javaClass)) }
        runCatching {
            bindService(Intent(this, SupervisorService::class.java),
                pullUpConn, Context.BIND_AUTO_CREATE)
        }
    }

    /** 认养成功(reattach 完成)后解除自持,回到纯被绑形态。 */
    internal fun releaseSupervisorHold() {
        if (supervisorHold.compareAndSet(true, false)) {
            runCatching { unbindService(pullUpConn) }
            stopSelf()
        }
    }

    /** 自终结合同:角色终结(detach/stop/失败)即安静收场。 */
    internal fun selfTerminate() {
        Log.i(TAG, "槽 ${ownSlot()} 自终结合同履行")
        stopSelf()
        scope.cancel()
        Process.killProcess(Process.myPid())
    }

    /** 本实例槽号 = KSP 子类序号(ProcessN → N)。 */
    private fun ownSlot(): Int =
        javaClass.simpleName.removePrefix("Process").toIntOrNull() ?: -1

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
        /* 自终结合同的兜底:worker 是纯被绑服务,最后一个 binding 消失
         * (supervisor 收割/slot 复用)即与进程同灭——否则陈旧角色 stub
         * 会污染槽位复用。supervisor 失联场景例外:onSupervisorLost 的
         * 临时自持让 service 处于 started 态,不会走到这里。 */
        Process.killProcess(Process.myPid())
    }

    companion object {
        private const val TAG = "WorkerService"
    }
}

/* —— sentry 角色:attach=Boot(平台+文件源)或重认养(换 session 回报
 * 真相),start=gofer+内核引导+init —— */

private class SentryStub(
    private val params: SpawnParams,
    private val appContext: Context,
    private val terminate: () -> Unit,
    private val onSupervisorLost: () -> Unit,
    private val releaseSupervisorHold: () -> Unit,
) : ISentry.Stub() {
    private val scope = CoroutineScope(
        SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var worker: SentryWorker? = null

    /* executor/gofer 死亡(地址空间/文件服务崩塌)→ 容器不可继续,
     * 停内核走正常退出链(Wait 报错 → ContainerExited → 自终结),
     * 而不是让 guest 线程在共享队列上永等。 */
    private val peerDeadOnce = AtomicBoolean(false)
    private val onPeerDead: () -> Unit = {
        if (peerDeadOnce.compareAndSet(false, true)) {
            Log.w("WorkerService", "地址空间/gofer 对端死亡——停容器 worker=${params.workerId}")
            worker?.stop()
        }
    }

    override fun attach(session: ISentrySession): SentryState {
        /* 入向落在 binder pool 线程(非主线程),直接执行。 */
        val existing = worker
        if (existing != null) {
            /* 重认养:supervisor 重启回本。extras 身份不变(同一 intent
             * 过滤键),只换会话并回报内核侧真相;状态回退/身份不符由
             * supervisor 侧对账判定。 */
            existing.swapSession(WorkerHost(session, onSupervisorLost, onPeerDead))
            releaseSupervisorHold()
            return stateOf(existing)
        }
        /* 首启:gomobile 上下文在此装配(加载 libgojni),随后 Boot。 */
        Seq.setContext(appContext)
        val paramsJson = JSONObject()
            .put("workerId", params.workerId)
            .put("containerId", params.containerId)
            .put("cacheRoot", appContext.cacheDir.absolutePath)
            .put("specJson", params.specJson)
            .toString()
        val w = Bind.sentryBoot(paramsJson, WorkerHost(session, onSupervisorLost, onPeerDead))
        worker = w
        scope.launch {
            /* 容器停止/Stop 后履行自终结合同(gomobile 同步等待在 IO 协程)。 */
            w.waitDone()
            terminate()
        }
        return stateOf(w)
    }

    private fun stateOf(w: SentryWorker): SentryState {
        val o = JSONObject(w.state())
        return SentryState(
            state = statusToState(o.getString("status")),
            exitCode = o.getInt("exitCode"),
            workerId = o.getString("workerId"),
            containerId = o.getString("containerId"),
            pid = Process.myPid(),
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
    private val terminate: () -> Unit,
) : IGofer.Stub() {
    private val scope = CoroutineScope(
        SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var worker: GoferWorker? = null

    /* attachMounts 是一次性握手(挂载表落进内核 VFS,二次交付无意义)。 */
    private val mountsDelivered = AtomicBoolean(false)

    override fun attachMounts(sources: MutableList<MountSpec>): Array<MountResult> {
        check(mountsDelivered.compareAndSet(false, true)) {
            "attachMounts 是一次性握手,重复调用非法"
        }
        val w = bootLocked()
        val specsJson = JSONArray().also { arr ->
            sources.forEach { s ->
                arr.put(JSONObject().put("path", s.path).put("readOnly", s.readOnly))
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

    override fun pid(): Int = Process.myPid()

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
        File(appContext.dataDir, "databases/rosetta.db").absolutePath
}

/* —— executor 角色:IAddressSpace 的 Kotlin 面,直调 uniffi 生成的 rust 绑定 —— */

private class AddressSpaceStub(
    private val params: SpawnParams,
    private val terminate: () -> Unit,
) : IAddressSpace.Stub() {
    override fun attach(systrapFds: Array<ParcelFileDescriptor>): AttachResult {
        require(systrapFds.size == 4) { "需要队列、现场、syscall 页和 FD 通道四个描述符" }
        /* fd 一 detach 即归 rust 所有(attach 任何路径都关闭);
         * liba64shim 由 uniffi/JNA 在首次调用时加载(Native.register),
         * 本调用在 binder pool 线程执行(非主线程,不额外过调度)。 */
        val fds = systrapFds.map { it.detachFd() }
        val capacity = shimAttach(fds, params.nativeThreads.toUInt()).toLong()
        return AttachResult(capacity, Process.myPid())
    }

    override fun detach() {
        runCatching { shimDetach() }
        terminate()
    }
}
