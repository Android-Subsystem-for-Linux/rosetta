/* KSP 为每个槽位生成独立 Service；Go 的阻塞入口在 IO 线程运行。 */
package com.github.rosetta.workers

import android.content.Intent
import android.util.Log
import com.github.rosetta.annotations.RosettaProcess
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.bind.Worker
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

@RosettaProcess(count = 512, name = "worker")
abstract class WorkerService : RosettaService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var worker: Worker? = null

    /** 本槽终身锁(owner 标记;进程寿命 = 锁寿命,内核释放即死讯)。 */
    @Volatile
    private var slotLock: SlotStore.SlotLock? = null

    override fun onCreate() {
        super.onCreate()
        /* 寿命自持(认领承重件):bind 创建的服务随认领者解绑/死亡
         * 被系统销毁——自起转 started 态,寿命与一切 binder 解耦。
         * 主线程只做 FGS 事务。 */
        startService(Intent(this, javaClass))
        startFgs("worker", ID)
    }

    /** 胜者回调(首个 onBind,唯一一次):写内容文件 → 自锁本槽
     * → boot 角色。Go 全链离主线程(IO 协程)。 */
    override fun onCreatorAssigned(attrs: RoleAttrs) {
        val slot = ownSlot()
        if (slot < 0) {
            Log.e(TAG, "槽号自证失败(类名 ${javaClass.simpleName})——孤儿即退")
            android.os.Process.killProcess(android.os.Process.myPid())
            return
        }
        scope.launch {
            /* 引导卡住时退出，内核会释放所有权锁。 */
            val bootDone = kotlinx.coroutines.CompletableDeferred<Unit>()
            scope.launch {
                val ok = kotlinx.coroutines.withTimeoutOrNull(30_000L) {
                    bootDone.await(); true
                } ?: false
                if (!ok) {
                    Log.w(TAG, "boot 30s 未成(槽 $slot role=${attrs.role})——楔死自收")
                    android.os.Process.killProcess(android.os.Process.myPid())
                }
            }
            try {
            SlotStore.init(filesDir)
            val lock = SlotStore.tryOwnerLock(slot)
            if (lock == null) {
                Log.w(TAG, "槽 $slot 已有所有者，当前进程退出")
                android.os.Process.killProcess(android.os.Process.myPid())
                return@launch
            }
            slotLock = lock
            // 所有权锁先于内容文件：认领者只会读到已接管的进程。
            SlotStore.writeContent(slot, SlotContent.newBuilder()
                .setRequestId(attrs.requestId)
                .setRole(attrs.role)
                .setContainerId(attrs.containerId)
                .setPid(android.os.Process.myPid())
                .build())
            Log.i(TAG, "槽 $slot 已接管，装配 role=${attrs.role}")
            val workerId = Bind.newWorkerID()
            startSpawnServer("rosetta.spawn.$workerId").start()
            /* 角色参数 = 胜者 extras 直传(spawn oneof 投影;
             * dataDir 本体 = 锚文件/日志/xattr 旁挂同根 [R9]:
             * code_cache/box64(dynacache)由此拼出)。 */
            val w = Bind.newWorker(
                dataDir.absolutePath, workerId,
                attrs.role, attrs.containerId,
                attrs.sentryEndpoint, attrs.nonce, attrs.rootPath,
            )
            worker = w
            bootDone.complete(Unit)
            /* 不返回(角色主循环:sentry = Membership + OCI 服役;
             * gofer/stub = Pair 会合 + 数据面;进程寿命 = 角色寿命) */
            try {
                w.serve()
            } catch (e: Exception) {
                /* serve 不遂 = 角色引导失败(典型 = 会合僵尸:点火放弃
                 * 件的迟到 boot,nonce 单销拒 Pair——拒止是设计行为)。
                 * 自知孤儿/失败即**安静自收**:未捕获异常 = 崩溃弹窗 +
                 * crash-loop 看门狗整包 force-stop(实测 baseline 长跑
                 * 中段整包被屠,18 目标殉葬在案)。 */
                Log.w(TAG, "serve 不遂,安静自收: ${e.message}")
                android.os.Process.killProcess(android.os.Process.myPid())
            }
            } catch (t: Throwable) {
                /* boot 段(写内容/自锁/gomobile 句柄)异常同律:安静
                 * 自收(见 serve 段注)。 */
                Log.w(TAG, "boot 不遂,安静自收: $t")
                android.os.Process.killProcess(android.os.Process.myPid())
            }
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int =
        START_NOT_STICKY // 唯一来源 = onCreate 自起;禁 redelivery

    /** 本实例槽号 = KSP 子类序号(ProcessN → N;实例自证,无 /proc)。 */
    private fun ownSlot(): Int =
        javaClass.simpleName.removePrefix("Process").toIntOrNull() ?: -1

    companion object {
        private const val TAG = "WorkerService"
        private const val ID = 0x7200
    }
}
