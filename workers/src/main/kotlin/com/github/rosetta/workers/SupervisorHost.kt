/* supervisor 进程内全部 binder/framework 操作的唯一家:
 * 对象流一律本层驱动(Go 只给决策与原始类型),禁止句柄注册表。
 * slot→binding 索引随连接生命周期清理,是 ServiceConnection 管理的
 * 自然组成部分,不是全局句柄表。 */
package com.github.rosetta.workers

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.util.Log
import com.github.rosetta.gobind.supervisor.Supervisor_
import com.github.rosetta.workers.parcel.AttachResult
import com.github.rosetta.workers.parcel.SpawnParams
import java.io.File
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout

class SupervisorHost(private val context: Context) {

    /* Go 侧死亡上报与台账查询口(supervisor 创建后由 Service 回填)。 */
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

    /** bind 指定 slot 的 worker 并返回(binding 句柄不出本层)。
     * 同步阻塞调用方线程(binder pool/IO 协程,均非主线程);
     * 超时/失败兜底解绑,不留无人知晓的僵尸 binding。 */
    fun bindWorkerLocal(slot: Int, params: SpawnParams): Binding = runBlocking {
        bindings[slot]?.let { return@runBlocking it }
        /* slot 复用前先按台账处死前一世进程(防冒充新身份)。 */
        killProcessByPid(supervisor.pidOfSlotOthers(slot.toLong(), params.workerId).toInt())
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
        val bound = if (Build.VERSION.SDK_INT >= 29) {
            context.bindService(intent, flags, { r -> connHandler.post(r) }, conn)
        } else {
            @Suppress("DEPRECATION")
            context.bindService(intent, conn, flags)
        }
        check(bound) {
            "bindService 被拒(slot=$slot role=${params.role})"
        }
        val binder = try {
            withTimeout(BIND_TIMEOUT_MS) { ready.await() }
        } catch (t: Throwable) {
            /* 超时后 AMS 侧连接仍在,迟到的 onServiceConnected 会完成一个
             * 无人索引的 binding(worker 永远挂在上面)——兜底解绑。 */
            runCatching { context.unbindService(conn) }
            throw t
        }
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

    /** 解除绑定并清理(reap/abort/ops kill):先按台账 pid 处死进程
     * (主线程卡死的 worker 不会响应 unbind 的 onDestroy),再解绑。 */
    fun killSlot(slot: Int) {
        killProcessByPid(supervisor.pidOfSlot(slot.toLong()).toInt())
        bindings.remove(slot)?.let { runCatching { context.unbindService(it.conn) } }
    }

    /* 台账 pid 强杀,带两重保险:0/自身 pid 跳过;/proc cmdline 必须是
     * 本包进程名(防 pid 复用后误杀无辜进程)。 */
    internal fun killProcessByPid(pid: Int) {
        if (pid <= 0 || pid == Process.myPid()) return
        val name = runCatching {
            File("/proc/$pid/cmdline").readBytes()
                .takeWhile { it != 0.toByte() }.toByteArray().decodeToString()
        }.getOrNull() ?: return
        if (!name.startsWith(context.packageName)) {
            Log.w(TAG, "pid $pid 进程名 $name 非本包,拒绝强杀(pid 复用防护)")
            return
        }
        /* pid 可能已被 OS 复用给本包另一世代的存活 worker:台账说了算。 */
        if (supervisor.pidAliveOwned(pid.toLong())) {
            Log.i(TAG, "pid $pid ($name) 属存活 worker,跳过(pid 复用)")
            return
        }
        Log.i(TAG, "处死台账 pid=$pid ($name)")
        runCatching { Process.killProcess(pid) }
    }

    /** attach 握手看门狗:超时就杀 slot。callee 卡死时 binder 调用不可
     * 中断——守候协程取消后,挂在 IO 池的线程随 killSlot 的进程死亡以
     * DeadObjectException 释放(有界泄漏,死亡即清)。 */
    internal fun <T> withWatchdog(slot: Int, block: () -> T): T = runBlocking {
        val pending = async(Dispatchers.IO) { block() }
        try {
            withTimeout(ATTACH_TIMEOUT_MS) { pending.await() }
        } catch (t: Throwable) {
            killSlot(slot)
            throw t
        }
    }

    /** IAddressSpace.attach 的 fd 打包:adoptFd 接管 detachFd 裸 fd,
     * transact 内核 dup 进 executor 后本侧副本即关(计划 FD 纪律:
     * 发送方返回后关闭自己的 PFD)。 */
    internal fun attachAddressSpace(proxy: IAddressSpace, fds: LongArray): AttachResult {
        require(fds.size == 4) { "需要队列、现场、syscall 页和 FD 通道四个描述符" }
        val parcels = fds.map { ParcelFileDescriptor.adoptFd(it.toInt()) }.toTypedArray()
        try {
            /* transact false 时 AIDL 生成代码返回 null(bind 与 attach 之间执行端
             * 死亡实测发生);不接住会变成空安全 NPE,错误原因全丢。 */
            return proxy.attach(parcels)
                ?: throw IllegalStateException("IAddressSpace.attach 未回包(binder 已死或事务未处理)")
        } finally {
            parcels.forEach { runCatching { it.close() } }
        }
    }

    companion object {
        private const val TAG = "SupervisorHost"
        const val EXTRA_SPAWN_PARAMS = "rosetta.spawn_params"
        private const val BIND_TIMEOUT_MS = 15_000L
        private const val ATTACH_TIMEOUT_MS = 30_000L
    }
}
