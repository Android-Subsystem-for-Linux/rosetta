/* System hosts only sentry/gofer; native initialization is role-local. */
package com.github.rosetta.processes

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
import com.github.rosetta.gobind.gofer.Gofer_ as NativeGofer
import com.github.rosetta.gobind.sentry.Sentry_ as NativeSentry
import com.github.rosetta.processes.parcel.ContainerInfo
import com.github.rosetta.processes.parcel.ExecutorUsage
import com.github.rosetta.processes.parcel.GoferDescription
import com.github.rosetta.processes.parcel.MountResult
import com.github.rosetta.processes.parcel.MountSpec
import com.github.rosetta.processes.parcel.SandboxId
import com.github.rosetta.processes.parcel.SentryBootstrap
import com.github.rosetta.processes.parcel.SentryChildren
import com.github.rosetta.processes.parcel.SentryDescription
import com.github.rosetta.processes.parcel.SentryState
import com.github.rosetta.processes.parcel.SystemId
import com.github.rosetta.processes.parcel.SystemLaunch
import go.Seq
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.json.JSONArray
import org.json.JSONObject

@RosettaProcess(count = 128, name = "system", isolated = false)
abstract class SystemService : Service() {
    private val shutdownScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val ending = AtomicBoolean(false)
    private var role: Role? = null
    private var startParams: SystemLaunch? = null

    private interface Role {
        val binder: IBinder
        fun bound() {}
        suspend fun close() {}
    }

    override fun onBind(intent: Intent?): IBinder? {
        @Suppress("DEPRECATION")
        val launch =
            intent?.getParcelableExtra<SystemLaunch>(SystemManager.EXTRA_LAUNCH) ?: return null
        role?.let {
            check(startParams == launch)
            return it.binder
        }
        check(frozenLaunch == null || frozenLaunch == launch) { "System process identity is fixed" }
        frozenLaunch = launch
        startParams = launch
        val selected: Role = when (launch) {
            is SystemLaunch.Sentry -> SentryRole(
                launch,
                this,
                SentryDescription(
                    launch.id,
                    processToken,
                    launch.containerId,
                    Process.myPid(),
                    Process.myUid(),
                ),
                ::selfTerminate,
            )

            is SystemLaunch.Gofer -> GoferRole(
                applicationContext,
                GoferDescription(
                    launch.id,
                    processToken,
                    launch.ownerSentryId,
                    Process.myPid(),
                    Process.myUid(),
                ),
                ::selfTerminate,
            )
        }
        role = selected
        selected.bound()
        return selected.binder
    }

    private fun selfTerminate() {
        if (!ending.compareAndSet(false, true)) return
        shutdownScope.launch {
            try {
                role?.close()
            } finally {
                stopSelf()
                Process.killProcess(Process.myPid())
            }
        }
    }
    override fun onDestroy() {
        selfTerminate()
        super.onDestroy()
    }
    private companion object {
        const val TAG = "SystemService"
        val processToken = java.util.UUID.randomUUID().toString()
        var frozenLaunch: SystemLaunch? = null
    }

    /* —— sentry 角色:initialize=Boot(平台+文件源)或重认养(换 session 回报
     * 真相),start=gofer+内核引导+init —— */

    private class SentryRole(
        private val params: SystemLaunch.Sentry,
        private val host: SystemService,
        private val description: SentryDescription,
        private val terminate: () -> Unit,
    ) : ISentry.Stub(),
        Role {
        override val binder: IBinder get() = asBinder()
        private val appContext = host.applicationContext
        private val supervisorHold = AtomicBoolean(false)
        private var selfConnection: ServiceConnection? = null

        override fun bound() {
            val connection = object : ServiceConnection {
                override fun onServiceConnected(name: ComponentName?, binder: IBinder?) {
                    // This self-binding only keeps the AMS Service alive during Supervisor loss.
                }
                override fun onServiceDisconnected(name: ComponentName?) {
                    // No endpoint is consumed by the self-binding.
                }
            }
            val intent = Intent(host, host.javaClass).putExtra(SystemManager.EXTRA_LAUNCH, params)
            check(host.bindService(intent, connection, Context.BIND_AUTO_CREATE)) {
                "sentry 自持绑定失败"
            }
            selfConnection = connection
        }
        private fun onSupervisorLost() {
            if (supervisorHold.compareAndSet(false, true)) Log.w(TAG, "sentry 等待 Supervisor 认养")
        }
        private fun releaseSupervisorHold() {
            supervisorHold.set(false)
        }
        override suspend fun close() {
            selfConnection?.let { runCatching { host.unbindService(it) } }
            selfConnection = null
            children.close()
            scope.cancel()
        }
        private val children = SentryChildBindings(appContext)
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        @Volatile
        private var runtime: NativeSentry? = null

        /* 只通知死亡事实;文件服务故障的业务处置由 Go runtime 决定。
         * executor 的死亡走其地址空间的原生哨兵,不在 Kotlin 停整个容器。 */
        private val onGoferDead: () -> Unit = { runtime?.peerLost("gofer") }

        private val runtimeMutex = Mutex()
        private fun <T> fromBinder(action: suspend () -> T): T {
            requireTrustedCaller()
            return runBlocking(Dispatchers.IO) { action() }
        }
        private fun requireTrustedCaller() {
            check(Binder.getCallingUid() == appContext.applicationInfo.uid)
        }
        override fun describeProcess(): SentryDescription = description

        override fun initialize(
            bootstrap: SentryBootstrap,
            host: ISentryHost,
            platform: IHostPlatform,
        ): SentryState = fromBinder {
            runtimeMutex.withLock {
                check(runtime == null) {
                    "sentry 已初始化，恢复请使用 reconnectHost"
                }
                val adapter =
                    SentryHostBinderAdapter(
                        host,
                        platform,
                        children,
                        ::onSupervisorLost,
                        onGoferDead,
                    )
                /* 首启:gomobile 上下文在此装配(加载 libgojni),随后 Boot。 */
                Seq.setContext(appContext)
                val paramsJson = JSONObject()
                    .put("containerId", params.containerId)
                    .put("cacheRoot", bootstrap.cacheRoot)
                    .put("dbFile", bootstrap.dbFile)
                    .put("specJson", params.specJson)
                    .put("memoryBackend", bootstrap.memoryBackend)
                    .toString()
                val w = Bind.sentryBoot(paramsJson, adapter, adapter.platformProxy)
                runtime = w
                scope.launch {
                    /* 容器停止/Stop 后履行自终结合同(gomobile 同步等待在 IO 协程)。 */
                    w.waitDone()
                    children.close()
                    terminate()
                }
                stateOf(w)
            }
        }

        override fun reconnectHost(host: ISentryHost, platform: IHostPlatform): SentryState =
            fromBinder {
                runtimeMutex.withLock {
                    val existing = requireRuntime()
                    val adapter =
                        SentryHostBinderAdapter(
                            host,
                            platform,
                            children,
                            ::onSupervisorLost,
                            onGoferDead,
                        )
                    existing.swapHost(adapter, adapter.platformProxy)
                    releaseSupervisorHold()
                    stateOf(existing)
                }
            }

        override fun children(): SentryChildren = fromBinder {
            val state = JSONObject(requireRuntime().executorUsage())
            val usage = state.keys().asSequence().associateWith {
                ExecutorUsage.valueOf(state.getString(it))
            }
            children.snapshot(usage)
        }
        override fun trimIdleExecutors() {
            requireTrustedCaller()
            requireRuntime().trimIdleExecutors()
        }

        private fun stateOf(w: NativeSentry): SentryState {
            val o = JSONObject(w.state())
            return SentryState(
                state = statusToState(o.getString("status")),
                exitCode = o.getInt("exitCode"),
                logicalCapacity = o.getLong("logicalCapacity"),
                memoryBackend = o.getInt("memoryBackend"),
            )
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) {
            /* fd 一 detach 即归 Go 所有(Start 任何路径都 closeFDs);
             * gomobile 是进程内调用,无"投递失败"态,本侧不再触碰。 */
            requireRuntime().start(fdOf(stdio, 0), fdOf(stdio, 1), fdOf(stdio, 2))
        }

        override fun pause() {
            requireRuntime().pause()
        }

        override fun resume() {
            requireRuntime().resume()
        }

        override fun signal(signo: Int, all: Boolean) {
            requireRuntime().signal(signo.toLong(), all)
        }

        override fun stop() {
            requireTrustedCaller()
            runtime?.stop() ?: terminate()
        }

        override fun releaseGofer(id: SystemId) = fromBinder {
            children.releaseGofer(id)
        }
        override fun releaseExecutor(id: SandboxId) = fromBinder {
            children.releaseExecutor(id)
        }

        override fun state(): SentryState {
            val w = runtime
                ?: return SentryState(ContainerInfo.STATE_CREATING, 0, 0, -1)
            return stateOf(w)
        }

        override fun exec(argv: Array<String>, stdio: Array<ParcelFileDescriptor?>): IExecSession {
            val processJson = JSONObject()
                .put("user", JSONObject().put("uid", 0).put("gid", 0))
                .put("args", JSONArray(argv.toList()))
                .put("env", JSONArray(listOf("PATH=/bin")))
                .put("cwd", "/")
                .toString()
            val w = requireRuntime()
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

        private fun requireRuntime(): NativeSentry =
            runtime ?: throw IllegalStateException("sentry 尚未 attach")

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

    private class GoferRole(
        private val appContext: Context,
        private val description: GoferDescription,
        private val terminate: () -> Unit,
    ) : IGofer.Stub(),
        Role {
        override val binder: IBinder get() = asBinder()
        override suspend fun close() {
            scope.cancel()
        }
        private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

        @Volatile
        private var runtime: NativeGofer? = null

        /* attachMounts 是一次性握手(挂载表落进内核 VFS,二次交付无意义)。 */
        private val mountsDelivered = AtomicBoolean(false)

        private val runtimeMutex = Mutex()
        private fun <T> fromBinder(action: suspend () -> T): T {
            check(Binder.getCallingUid() == appContext.applicationInfo.uid)
            return runBlocking(Dispatchers.IO) { action() }
        }
        override fun describeProcess(): GoferDescription = description

        override fun stop() {
            check(Binder.getCallingUid() == appContext.applicationInfo.uid)
            terminate()
        }

        override fun attachMounts(sources: MutableList<MountSpec>): Array<MountResult> =
            fromBinder {
                check(mountsDelivered.compareAndSet(false, true)) {
                    "attachMounts 是一次性握手,重复调用非法"
                }
                val w = runtimeMutex.withLock { boot() }
                val specsJson = JSONArray().also { arr ->
                    sources.forEach { s ->
                        arr.put(
                            JSONObject().put(
                                "path",
                                s.path,
                            ).put(
                                "readOnly",
                                s.readOnly,
                            ).put("hostUDS", s.hostUDS).put("hostFifo", s.hostFifo),
                        )
                    }
                }.toString()
            /* 返回的 MountResult.fd 在 transact 写回复时才随内核 dup 进调用方;
             * 本侧副本无法在方法体内关闭(提前关=回复里带死 fd),由 GC 收尾——
             * 每容器一次,量有界。 */
                val reply = JSONArray(w.attachMounts(specsJson))
                Array(reply.length()) { i ->
                    val o = reply.getJSONObject(i)
                    MountResult(
                        ParcelFileDescriptor.adoptFd(o.getInt("fd")),
                        o.getBoolean("isFile"),
                    )
                }
            }

        private fun boot(): NativeGofer {
            runtime?.let { return it }
            /* gomobile 上下文在首个角色调用(IO 线程)装配,不占 onBind。 */
            Seq.setContext(appContext)
            val w = Bind.goferBoot()
            runtime = w
            scope.launch {
                /* 全部 LISAFS 连接断开(sentry 消亡)即履行自终结合同。 */
                w.waitDone()
                terminate()
            }
            return w
        }
    }
}
