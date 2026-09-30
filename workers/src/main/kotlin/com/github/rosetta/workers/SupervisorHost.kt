/* supervisor 进程内全部 binder/framework 操作的唯一家:
 * 对象流一律本层驱动(Go 只给决策与原始类型),禁止句柄注册表。
 * slot→binding 索引随连接生命周期清理,是 ServiceConnection 管理的
 * 自然组成部分,不是全局句柄表。 */
package com.github.rosetta.workers

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.supervisor.Supervisor_
import com.github.rosetta.workers.parcel.SpawnParams
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import java.util.concurrent.ConcurrentHashMap

class SupervisorHost(private val context: Context) {

    /* Go 侧 death 上报口(supervisor 创建后由 Service 回填)。 */
    @Volatile
    lateinit var supervisor: Supervisor_

    /** 一个被 bind 的 worker:连接 + 角色代理 + 身份。 */
    class Binding internal constructor(
        val conn: ServiceConnection,
        val proxy: Any,
        val workerId: String,
        val slot: Int,
    )

    private val bindings = ConcurrentHashMap<Int, Binding>()

    /* ServiceConnection 回调专用线程(线程纪律:永不沾主线程)。 */
    private val connThread = HandlerThread("supervisor-host").apply { start() }
    private val connHandler = Handler(connThread.looper)

    fun bindingByWorkerId(workerId: String): Binding? =
        bindings.values.firstOrNull { it.workerId == workerId }

    /** bind 指定 slot 的 worker 并返回(binding 句柄不出本层)。 */
    fun bindWorkerLocal(slot: Int, params: SpawnParams): Binding = runBlocking {
        bindings[slot]?.let { return@runBlocking it }
        val ready = CompletableDeferred<IBinder>()
        val conn = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) {
                ready.complete(binder)
            }

            override fun onServiceDisconnected(name: ComponentName) {}
        }
        val intent = Intent(context, WorkerServiceGroup.of(slot))
            .putExtra(EXTRA_SPAWN_PARAMS, params)
        /* BIND_IMPORTANT:FGS 的前台优先级经 binding 传递(真机对账项)。
         * Executor 重载需 API 29;26-28 回退三参(回调落主线程,仅旧机容忍)。 */
        val flags = Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT
        val bound = if (android.os.Build.VERSION.SDK_INT >= 29) {
            context.bindService(intent, flags, { r -> connHandler.post(r) }, conn)
        } else {
            @Suppress("DEPRECATION")
            context.bindService(intent, conn, flags)
        }
        check(bound) {
            "bindService 被拒(slot=$slot role=${params.role})"
        }
        val binder = withTimeout(BIND_TIMEOUT_MS) { ready.await() }
        val proxy: Any = when (params.role) {
            SpawnParams.ROLE_SENTRY -> ISentry.Stub.asInterface(binder)
            SpawnParams.ROLE_EXECUTOR -> IAddressSpace.Stub.asInterface(binder)
            SpawnParams.ROLE_GOFER -> IGofer.Stub.asInterface(binder)
            else -> error("未知角色 ${params.role}")
        }
        val binding = Binding(conn, proxy, params.workerId, slot)
        bindings[slot] = binding
        /* 角色对象死亡:清索引、解绑(否则 AMS 会按崩溃服务策略重启出
         * 无 extras 的僵尸进程)并上报 Go 台账。 */
        runCatching {
            binder.linkToDeath({
                bindings.remove(slot)
                runCatching { context.unbindService(conn) }
                supervisor.markWorkerDead(params.workerId)
            }, 0)
        }.onFailure { Log.w(TAG, "linkToDeath 装配失败: $it") }
        binding
    }

    /** 解除绑定(reap/abort/ops kill;进程回收由自终结合同与 AMS 负责)。 */
    fun killSlot(slot: Int) {
        val binding = bindings.remove(slot) ?: return
        runCatching { context.unbindService(binding.conn) }
    }

    /** IAddressSpace.attach 的 fd 打包(所有权随行移交)。 */
    internal fun attachAddressSpace(proxy: IAddressSpace, fds: LongArray): Long {
        require(fds.size == 4) { "需要队列、现场、syscall 页和 FD 通道四个描述符" }
        val parcels = fds.map { ParcelFileDescriptor.adoptFd(it.toInt()) }.toTypedArray()
        return proxy.attach(parcels)
    }

    companion object {
        private const val TAG = "SupervisorHost"
        const val EXTRA_SPAWN_PARAMS = "rosetta.spawn_params"
        private const val BIND_TIMEOUT_MS = 15_000L
    }
}
