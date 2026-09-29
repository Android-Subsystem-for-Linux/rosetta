/* KSP 为每个槽位生成独立 Service。worker 不 FGS、不自持:
 * 全部启动输入经 bind Intent extras(SpawnParams)一次交付;
 * onBind 立即返回角色 stub,native init 在 Dispatchers.IO;
 * 自终结合同:角色终结(detach/stop/连接尽断)即安静收场。 */
package com.github.rosetta.workers

import android.content.Intent
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.MountResult
import com.github.rosetta.workers.parcel.MountSpec
import com.github.rosetta.workers.parcel.SentryState
import com.github.rosetta.workers.parcel.SpawnParams
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.io.File

@RosettaProcess(count = 512, name = "worker")
abstract class WorkerService : RosettaService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var roleBinder: IBinder? = null

    override fun onBind(intent: Intent?): IBinder? {
        roleBinder?.let { return it }
        @Suppress("DEPRECATION")
        val params = intent?.getParcelableExtra<SpawnParams>(SupervisorHost.EXTRA_SPAWN_PARAMS)
            ?: run {
                Log.w(TAG, "onBind 缺 SpawnParams——非 supervisor 来源,拒绝")
                return null
            }
        val binder: IBinder = when (params.role) {
            SpawnParams.ROLE_SENTRY -> SentryStub(params, cacheDir.absolutePath, ::selfTerminate)
            SpawnParams.ROLE_EXECUTOR -> AddressSpaceStub(params, ::selfTerminate)
            SpawnParams.ROLE_GOFER -> GoferStub(params, dataDir.absolutePath, ::selfTerminate)
            else -> {
                Log.e(TAG, "未知角色 ${params.role}")
                return null
            }
        }
        roleBinder = binder
        Log.i(TAG, "槽 ${ownSlot()} 装配 role=${params.role} worker=${params.workerId}")
        if (params.role == SpawnParams.ROLE_EXECUTOR) {
            scope.launch {
                /* executor 的 rust so 由 uniffi 绑定引导(阶段 4)。 */
                runCatching { System.loadLibrary("a64shim") }
                    .onFailure {
                        Log.e(TAG, "加载 liba64shim 失败: $it——安静自收")
                        selfTerminate()
                    }
            }
        }
        return binder
    }

    /** 自终结合同:角色终结(detach/stop/失败)即安静收场。 */
    internal fun selfTerminate() {
        Log.i(TAG, "槽 ${ownSlot()} 自终结合同履行")
        stopSelf()
        scope.cancel()
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    /** 本实例槽号 = KSP 子类序号(ProcessN → N)。 */
    private fun ownSlot(): Int =
        javaClass.simpleName.removePrefix("Process").toIntOrNull() ?: -1

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
        /* 自终结合同的兜底:worker 是纯被绑服务,最后一个 binding 消失
         * (supervisor 收割/slot 复用)即与进程同灭——否则陈旧角色 stub
         * 会污染槽位复用。 */
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    companion object {
        private const val TAG = "WorkerService"
    }
}

/* —— sentry 角色:attach=Boot(平台+文件源),start=gofer+内核引导+init —— */

private class SentryStub(
    private val params: SpawnParams,
    private val cacheRoot: String,
    private val terminate: () -> Unit,
) : ISentry.Stub() {
    private val scope = kotlinx.coroutines.CoroutineScope(
        kotlinx.coroutines.SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var worker: com.github.rosetta.gobind.sentry.Worker? = null

    override fun attach(session: ISentrySession): SentryState {
        val paramsJson = JSONObject()
            .put("workerId", params.workerId)
            .put("containerId", params.containerId)
            .put("cacheRoot", cacheRoot)
            .put("specJson", params.specJson)
            .toString()
        val w = Bind.sentryBoot(paramsJson, WorkerHost(session))
        worker = w
        scope.launch {
            /* 容器停止/Stop 后履行自终结合同(gomobile 同步等待在 IO 协程)。 */
            w.waitDone()
            terminate()
        }
        return SentryState(ContainerInfo.STATE_CREATED, 0)
    }

    override fun start(stdio: Array<ParcelFileDescriptor?>) {
        Log.i("WorkerService", "SentryStub.start: 交付 stdio 启动容器 init")
        requireWorker().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        Log.i("WorkerService", "SentryStub.start: Go Start 已返回")
    }

    override fun pause() {
        requireWorker().pause()
    }

    override fun resume() {
        requireWorker().resume()
    }

    override fun signal(signo: Int) {
        requireWorker().signal(signo.toLong(), true)
    }

    override fun stop() {
        worker?.stop()
    }

    override fun state(): SentryState {
        val w = worker ?: return SentryState(ContainerInfo.STATE_CREATING, 0)
        val o = JSONObject(w.state())
        val status = o.getString("status")
        val code = o.getInt("exitCode")
        val state = when (status) {
            "created" -> ContainerInfo.STATE_CREATED
            "running" -> ContainerInfo.STATE_RUNNING
            "paused" -> ContainerInfo.STATE_PAUSED
            "stopped" -> ContainerInfo.STATE_STOPPED
            else -> ContainerInfo.STATE_CREATING
        }
        return SentryState(state, code)
    }

    override fun exec(
        argv: Array<String>,
        stdio: Array<ParcelFileDescriptor?>,
    ): IExecSession {
        val processJson = JSONObject()
            .put("user", JSONObject().put("uid", 0).put("gid", 0))
            .put("args", org.json.JSONArray(argv.toList()))
            .put("env", org.json.JSONArray(listOf("PATH=/bin")))
            .put("cwd", "/")
            .toString()
        val session = requireWorker().exec(processJson, fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        return object : IExecSession.Stub() {
            override fun signal(signo: Int) {
                // TODO(阶段3): exec 进程级信号(经会话 kill)。
            }

            override fun addListener(l: IExecSessionListener) {
                session.addExitListener { code -> runCatching { l.onExit(code.toInt()) } }
            }
        }
    }

    private fun requireWorker(): com.github.rosetta.gobind.sentry.Worker =
        worker ?: throw IllegalStateException("sentry 尚未 attach")

    private fun fdOf(stdio: Array<ParcelFileDescriptor?>, index: Int): Long =
        stdio.getOrNull(index)?.detachFd()?.toLong() ?: -1L
}

/* —— gofer 角色:首个 attachMounts 前 Boot,连接尽断自终 —— */

private class GoferStub(
    private val params: SpawnParams,
    private val dataRoot: String,
    private val terminate: () -> Unit,
) : IGofer.Stub() {
    private val scope = kotlinx.coroutines.CoroutineScope(
        kotlinx.coroutines.SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var worker: com.github.rosetta.gobind.gofer.Worker? = null

    override fun attachMounts(sources: MutableList<MountSpec>): Array<MountResult> {
        val w = worker ?: bootLocked()
        val specsJson = org.json.JSONArray().also { arr ->
            sources.forEach { s ->
                arr.put(JSONObject().put("path", s.path).put("readOnly", s.readOnly))
            }
        }.toString()
        val reply = org.json.JSONArray(w.attachMounts(specsJson))
        return Array(reply.length()) { i ->
            val o = reply.getJSONObject(i)
            MountResult(
                ParcelFileDescriptor.adoptFd(o.getInt("fd")),
                o.getBoolean("isFile"),
            )
        }
    }

    @Synchronized
    private fun bootLocked(): com.github.rosetta.gobind.gofer.Worker {
        worker?.let { return it }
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
        File(dataRoot, "databases/rosetta.db").absolutePath
}

/* —— executor 角色:IAddressSpace 的 Kotlin 面,直调 uniffi 生成的 rust 绑定 —— */

private class AddressSpaceStub(
    private val params: SpawnParams,
    private val terminate: () -> Unit,
) : IAddressSpace.Stub() {
    override fun attach(systrapFds: Array<ParcelFileDescriptor>): Long {
        require(systrapFds.size == 4) { "需要队列、现场、syscall 页和 FD 通道四个描述符" }
        /* fd 所有权随 uniffi 调用移交 rust(映射/dup 完成后由 rust 关闭)。 */
        val fds = systrapFds.map { it.detachFd() }
        Log.i("WorkerService", "AddressSpaceStub.attach: uniffi 调用 nativeThreads=${params.nativeThreads}")
        val capacity = com.github.rosetta.a64shim.attach(fds, params.nativeThreads.toUInt()).toLong()
        Log.i("WorkerService", "AddressSpaceStub.attach: uniffi 返回 $capacity")
        return capacity
    }

    override fun detach() {
        runCatching { com.github.rosetta.a64shim.detach() }
        terminate()
    }
}
