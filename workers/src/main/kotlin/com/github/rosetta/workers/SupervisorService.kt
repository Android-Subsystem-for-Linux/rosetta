/*
 * SupervisorService.kt —— 进程树的根,唯一 FGS。
 *
 * 职责(:supervisor 进程):
 *   - Kotlin:binder/framework plumbing 的唯一宿主(SupervisorHost)、
 *     FGS 事务、runsc 门铃接收、对象流驱动(createContainer/认养);
 *   - Go(core/pkg/supervisor):编排决策、容器/worker 台账、SQLite。
 * 它会死:worker 经 binding 死亡感知并把它拉起(类直 bind);
 * 拉起后 Kotlin 按 RecoverList 逐个重绑+attach 认养,Go 落账。
 * 拉起后若后台不能 startForeground(Android 12+),先非 FGS 运行,
 * 待门铃/UI 复装。
 */
package com.github.rosetta.workers

import android.content.Intent
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.supervisor.Supervisor_
import com.github.rosetta.workers.SentrySessionStub.Companion.paramsOf
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.SpawnParams
import com.github.rosetta.workers.parcel.WorkerInfo
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

class SupervisorService : RosettaService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var supervisor: Supervisor_? = null

    private lateinit var host: SupervisorHost

    override fun onCreate() {
        super.onCreate()
        startFgs("supervisor", ID)
        host = SupervisorHost(this)
        scope.launch {
            try {
                val s = Bind.newSupervisor(dataDir.absolutePath)
                host.supervisor = s
                supervisor = s
                recover(s)
                Log.i(TAG, "supervisor 就绪(恢复完成)")
            } catch (t: Throwable) {
                Log.e(TAG, "supervisor 启动失败: $t")
            }
        }
    }

    /** 认养:按台账逐个重绑;sentry 注入新 session 并 state() 对账,
     * 空状态(新进程冒充)标记死亡;其余角色仅重绑挂 linkToDeath。 */
    private fun recover(s: Supervisor_) {
        val entries = JSONArray(s.recoverList())
        for (i in 0 until entries.length()) {
            val e = entries.getJSONObject(i)
            val workerId = e.getString("workerId")
            runCatching {
                val params = SpawnParams(
                    workerId = workerId,
                    role = e.getString("role"),
                    containerId = e.optString("containerId"),
                    requestId = e.optString("requestId"),
                    nativeThreads = e.optInt("nativeThreads"),
                    specJson = if (e.isNull("specJson")) null else e.getString("specJson"),
                )
                val binding = host.bindWorkerLocal(e.getInt("slot"), params)
                if (params.role == SpawnParams.ROLE_SENTRY) {
                    val session = s.newSentrySession(params.containerId)
                    val state = (binding.proxy as ISentry).attach(SentrySessionStub(session, host))
                    if (state.state == ContainerInfo.STATE_CREATING) {
                        error("sentry $workerId 对账为空(新进程冒充)")
                    }
                }
                s.markWorkerRecovered(workerId)
            }.onFailure {
                Log.w(TAG, "认养失败 worker=$workerId: $it")
                s.markWorkerDead(workerId)
            }
        }
    }

    /** UI/runsc 桥的对象入口(ISupervisor 对象协议)。 */
    override fun onBind(intent: Intent?): IBinder = object : ISupervisor.Stub() {

        override fun createContainer(params: ContainerParams): IContainer {
            val s = requireSupervisor()
            val ticket = s.beginCreateContainer(params.containerId, params.specJson)
            val spawn = paramsOf(ticket.paramsJson)
            try {
                val binding = host.bindWorkerLocal(ticket.slot.toInt(), spawn)
                val session = s.newSentrySession(params.containerId)
                (binding.proxy as ISentry).attach(SentrySessionStub(session, host))
                val container = s.finishCreateContainer(params.containerId, spawn.workerId)
                return ContainerStub(container, binding)
            } catch (t: Throwable) {
                host.killSlot(ticket.slot.toInt())
                s.abortCreateContainer(params.containerId)
                throw t
            }
        }

        override fun getContainer(containerId: String): IContainer? {
            val s = supervisor ?: return null
            val container = s.getContainer(containerId) ?: return null
            val state = JSONObject(container.state())
            val binding = host.bindingByWorkerId(state.optString("sentryWorkerId"))
                ?: return null
            return ContainerStub(container, binding)
        }

        override fun listContainers(): MutableList<ContainerInfo> {
            val arr = JSONArray(requireSupervisor().listContainers())
            return (0 until arr.length()).mapTo(mutableListOf()) { i ->
                val o = arr.getJSONObject(i)
                ContainerInfo(
                    containerId = o.getString("containerId"),
                    state = o.getInt("state"),
                    exitCode = o.getInt("exitCode"),
                    sentryWorkerId = o.optString("sentryWorkerId").takeIf { it.isNotEmpty() },
                )
            }
        }

        override fun listWorkers(): MutableList<WorkerInfo> {
            val arr = JSONArray(requireSupervisor().listWorkers())
            return (0 until arr.length()).mapTo(mutableListOf()) { i ->
                val o = arr.getJSONObject(i)
                WorkerInfo(
                    workerId = o.getString("workerId"),
                    slot = o.getInt("slot"),
                    role = o.getString("role"),
                    containerId = o.optString("containerId").takeIf { it.isNotEmpty() },
                    pid = o.getInt("pid"),
                    state = o.getInt("state"),
                )
            }
        }

        override fun killWorker(workerId: String) {
            val s = requireSupervisor()
            val arr = JSONArray(s.listWorkers())
            for (i in 0 until arr.length()) {
                val o = arr.getJSONObject(i)
                if (o.getString("workerId") == workerId) {
                    host.killSlot(o.getInt("slot"))
                    break
                }
            }
            s.markWorkerDead(workerId)
        }

        override fun version(): Int = requireSupervisor().version().toInt()

        private fun requireSupervisor(): Supervisor_ =
            supervisor ?: throw IllegalStateException("supervisor 未就绪")
    }

    /** runsc 门铃:`am start-foreground-service` 的 extras 落点;
     * 帧桥在阶段 3 接入,这里先把 port+token 记下来。 */
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val port = intent?.getIntExtra(EXTRA_EDGE_PORT, 0) ?: 0
        val token = intent?.getStringExtra(EXTRA_EDGE_TOKEN)
        if (port > 0 && !token.isNullOrEmpty()) {
            Log.i(TAG, "runsc 门铃: port=$port(帧桥阶段 3 接入)")
            // TODO(阶段3): 回拨 runsc 的 127.0.0.1:port,轻量帧握手(token 校验)。
        }
        return START_NOT_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
        android.os.Process.killProcess(android.os.Process.myPid())
    }

    /** IContainer 的 Kotlin stub:Go 容器对象(台账/监听)+
     * worker binding(操作转发),事件经 Go 回调扇出到 binder 监听者。 */
    private inner class ContainerStub(
        private val container: com.github.rosetta.gobind.supervisor.Container,
        private val binding: SupervisorHost.Binding,
    ) : IContainer.Stub() {
        private val listeners = java.util.concurrent.CopyOnWriteArrayList<IContainerListener>()

        init {
            container.addExitListener { code ->
                listeners.forEach { l -> runCatching { l.onExit(code.toInt()) } }
            }
        }

        override fun start(stdio: Array<ParcelFileDescriptor?>) {
            (binding.proxy as ISentry).start(stdio)
            container.markRunning()
        }

        override fun pause() {
            (binding.proxy as ISentry).pause()
            container.markPaused()
        }

        override fun resume() {
            (binding.proxy as ISentry).resume()
            container.markRunning()
        }

        override fun signal(signo: Int) {
            (binding.proxy as ISentry).signal(signo)
        }

        override fun state(): ContainerInfo {
            val o = JSONObject(container.state())
            return ContainerInfo(
                containerId = o.getString("containerId"),
                state = o.getInt("state"),
                exitCode = o.getInt("exitCode"),
                sentryWorkerId = o.optString("sentryWorkerId").takeIf { it.isNotEmpty() },
            )
        }

        override fun exec(argv: Array<String>, stdio: Array<ParcelFileDescriptor?>): IExecSession {
            // TODO(阶段3): exec 会话接入后返回真实对象。
            throw UnsupportedOperationException("exec 阶段 3 接入")
        }

        override fun delete() {
            runCatching { (binding.proxy as ISentry).stop() }
            host.killSlot(binding.slot)
            container.delete()
        }

        override fun addListener(l: IContainerListener) {
            listeners.add(l)
        }

        override fun removeListener(l: IContainerListener) {
            listeners.remove(l)
        }
    }

    companion object {
        private const val TAG = "SupervisorService"
        private const val ID = 0x7201
        const val EXTRA_EDGE_PORT = "rosetta.edge.port"
        const val EXTRA_EDGE_TOKEN = "rosetta.edge.token"
    }
}
