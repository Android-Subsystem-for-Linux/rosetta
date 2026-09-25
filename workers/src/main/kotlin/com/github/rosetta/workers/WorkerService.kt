/*
 * WorkerService.kt —— 槽位进程 service(红线 10;worker-lifecycle.md §2)
 *
 * KSP 生成的 WorkerServiceGroup.Process0…511(进程名 :worker0…511)
 * 是全部并发槽位;N=512:<service> 硬顶 1000/应用,余量留给应用自身。
 *
 * 出生即身份(认领协议 v3):首个 onBind 的胜者 extras = 唯一角色
 * 来源(首 bind 胜出裁决,无空壳、无池、无演化)。存活流:读
 * extras → **写内容文件**(原子 rename;锁外——rename 即正确性)
 * → **自锁本槽终身**(重试窗,点火者释放即得;终不得 = 自知孤儿
 * 即退)→ 装配角色 boot。锁在 = 本进程是该槽 owner(F_GETLK 等价
 * 真相,收割流据此)。
 *
 * onCreate 只起 FGS + 自起保寿命(主线程唯一事务);Go 全链
 * (libgojni 类初始化 + 句柄 + 阻塞 Serve)在 Dispatchers.IO 协程
 * ——主线程零 Go 触点(拍板 2026-09-12:191MB 级 .so 的加载/重
 * 定位卡主线程 = 后台 ANR 屠壳,实测 spawn 风暴根因)。
 */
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
            /* boot 楔死看门狗:自锁后 30s 未达 serve() = 楔死自收。
             * 楔死壳持锁 = 槽位毒化(点火扫到锁 = 撞活,超时放弃件
             * 又源源不断——实测长跑后段槽位成片毒化,spawn 点火
             * DeadlineExceeded 在案);楔因未定(戒断点在 gomobile
             * 句柄创建段),有界自收是构造性闭合。 */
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
            // 写内容文件:锁外,原子 rename 即正确性——点火者正等此
            // 帧;写毕自锁,自锁在 = 本槽 owner 终身(F_GETLK 等价
            // 真相)。挂起等锁,不占线程。
            SlotStore.init(filesDir)
            SlotStore.writeContent(slot, SlotContent.newBuilder()
                .setRequestId(attrs.requestId)
                .setRole(attrs.role)
                .setContainerId(attrs.containerId)
                .setPid(android.os.Process.myPid())
                .build())
            val lock = SlotStore.lockRetry(slot, 5_000L)
            if (lock == null) {
                /* 自锁终不得 = 点火者已弃(超时换槽/死亡)或他者已在
                 * 槽——自知孤儿即退(会合无门,不驻留) */
                Log.w(TAG, "自锁槽 $slot 终不得——孤儿即退")
                android.os.Process.killProcess(android.os.Process.myPid())
                return@launch
            }
            slotLock = lock
            Log.i(TAG, "槽 $slot 自锁 owner,装配 role=${attrs.role}")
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
