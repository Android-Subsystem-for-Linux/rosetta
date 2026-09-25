/*
 * RosettaService.kt —— 三分 Service 的共享抽象基类(红线 10;
 * worker-lifecycle.md §2)
 *
 * 共享装配:FGS(内联 + 固定 label)+ 伴生 spawn 服务 + **spawn
 * 认领协议 v3**(槽位锁 + request_id 内容文件;唯一不变式:一槽
 * 一锁,锁在谁手谁是 owner;归因 = 内容文件 request_id 比对。
 * 并发正确性由系统特性仲裁:flock NB / 进程内 CAS / 原子
 * rename——算法面只剩顺序执行)。
 *
 * Android 约束背景:一个 manifest <service> 条目只绑一个进程——N 个
 * 并发进程必须 N 个条目 N 个进程名(Chrome/Gecko 同款);占位条目与
 * 子类全部由 KSP 生成,禁止手写。**槽位概念止于本层**:Go 只见
 * Spawn(params) → ok/exhausted(worker-lifecycle.md §2.1)。
 */
package com.github.rosetta.workers

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.ComponentName
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.util.Log
import com.github.rosetta.workers.spawn.v1.SpawnGrpcKt
import com.github.rosetta.workers.spawn.v1.SpawnProto
import com.github.rosetta.uds.UnixAddress
import com.github.rosetta.uds.UnixServerSocketFactory
import io.grpc.InsecureServerCredentials
import io.grpc.okhttp.OkHttpServerBuilder
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

abstract class RosettaService : Service() {

    /* —— 首 bind 胜出 = 唯一角色来源(v3 裁决面;角色参数只此一处
     * 消费——其后 onBind 只答观测面,不重复装配)—— */
    private val onBindCount = java.util.concurrent.atomic.AtomicInteger(0)
    private val roleAssigned = java.util.concurrent.atomic.AtomicBoolean(false)

    /** 胜者 extras 投影的角色参数(首个 onBind 首写;其后只读)。 */
    @Volatile
    var roleAttrs: RoleAttrs? = null
        private set

    /** 角色参数(spawn oneof 的 extras 投影;子类 boot 输入)。 */
    class RoleAttrs(
        @JvmField val requestId: String,
        @JvmField val role: String,
        @JvmField val containerId: String,
        @JvmField val sentryEndpoint: String,
        @JvmField val nonce: String,
        @JvmField val rootPath: String,
    )

    private val workerBinder = object : IWorker.Stub() {
        override fun status(): WorkerStatus = WorkerStatus(
            procName = procName(),
            pid = android.os.Process.myPid(),
            onBindCount = onBindCount.get(),
        )
    }

    /** bindService 面 = IWorker 观测(生命周期回调之外的第二用途)。 */
    override fun onBind(intent: Intent?): IBinder {
        onBindCount.incrementAndGet()
        if (intent != null && roleAssigned.compareAndSet(false, true)) {
            roleAttrs = RoleAttrs(
                requestId = intent.getStringExtra(EXTRA_REQUEST_ID) ?: "",
                role = intent.getStringExtra(EXTRA_ROLE) ?: "",
                containerId = intent.getStringExtra(EXTRA_CONTAINER_ID) ?: "",
                sentryEndpoint = intent.getStringExtra(EXTRA_SENTRY_ENDPOINT) ?: "",
                nonce = intent.getStringExtra(EXTRA_NONCE) ?: "",
                rootPath = intent.getStringExtra(EXTRA_ROOT_PATH) ?: "",
            )
            Log.i(TAG, "首 bind 胜出 role=${roleAttrs?.role} container=${roleAttrs?.containerId}")
            onCreatorAssigned(roleAttrs!!)
        }
        return workerBinder
    }

    /** 胜者回调(首个 onBind 时触发,唯一一次;子类在其中读角色
     * 参数并 boot——回调线程 = binder 线程,重活转协程)。 */
    protected open fun onCreatorAssigned(attrs: RoleAttrs) {}

    private fun procName(): String =
        if (android.os.Build.VERSION.SDK_INT >= 28) {
            android.app.Application.getProcessName()
        } else {
            java.io.File("/proc/self/cmdline").readText().trimEnd(0.toChar())
        }

    // —— spawn 认领协议 v3(点火流/收割流;SlotStore 原语)——

    /** 进程内串行件(顺扫+bind+等内容全段;跨进程互斥归 flock)。 */
    private val claimMutex = Mutex()

    /** 单槽内容等待预算(ms;worker 写内容 = 进程创建到首个 onBind
     * 量级。冷起实测:六路并发长跑下单 boot 可达秒级——2s 预算 =
     * 点火系统性放弃健康 boot,放弃件迟来自锁成僵尸 churn(槽位
     * 毒化 → spawn DeadlineExceeded,baseline 殉葬在案);15s 覆盖
     * 负载下冷 boot p99。 */
    private val contentWaitMs = 15_000L

    /**
     * 点火流(单次;posix_spawn 语义):claimMutex 内顺扫 0..511 →
     * 首个 flock(LOCK_EX|LOCK_NB)得手 → bindService(extras{
     * request_id + 角色参数}) → 等内容文件 request_id 匹配 → 释锁
     * = claimed。超时无文件(boot 夭折)/ request_id 不符(撞进
     * 活进程)= 释锁换下一槽。512 全锁 = exhausted(精确背压,
     * 锁即真相,非 AMS hint)。返回 = (claimed, exhausted)。
     */
    private suspend fun claimProcess(attrs: RoleAttrs): Pair<Boolean, Boolean> =
        withContext(Dispatchers.IO) {
            claimMutex.withLock {
                SlotStore.init(filesDir)
                for (slot in 0 until SlotStore.COUNT) {
                    val lock = SlotStore.tryLock(slot) ?: continue
                    try {
                        /* 异邦内容 = 跳过不绑:槽内有他人 boot(在飞或
                         * 僵尸)。**绑了也白绑还要命**:同 service 实例
                         * 的 roleAssigned CAS 已被首 bind 消费,再 bind
                         * = 无操作空持锁(实测:两路认领(stage g/l)撞
                         * 同槽,后 claim 空持 15s,前 worker 自锁 5s
                         * 预算尽亡——双输,spawn 系统性假死在案)。
                         * 陈旧帧清账归收割流(容器维度),点火不删。 */
                        val c = SlotStore.readContent(slot)
                        if (c != null && c.requestId != attrs.requestId) {
                            continue
                        }
                        bindForClaim(slot, attrs)
                        if (SlotStore.awaitContent(slot, attrs.requestId, contentWaitMs)) {
                            return@withLock true to false
                        }
                        Log.w(TAG, "claim: 槽 $slot 内容不逮(夭折),换槽")
                    } finally {
                        lock.release()
                    }
                }
                return@withLock false to true // 512 全锁:精确背压
            }
        }

    /** 点火 bind:触发进程创建并交付 extras(唯一用途;进程自起
     * 保寿命,binding 不承重)。 */
    private fun bindForClaim(slot: Int, attrs: RoleAttrs) {
        val conn = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, b: IBinder) {
                runCatching { unbindService(this) }
            }

            override fun onServiceDisconnected(name: ComponentName) {}
        }
        val it = Intent().setClassName(packageName, WorkerServiceGroup.of(slot).name)
            .putExtra(EXTRA_REQUEST_ID, attrs.requestId)
            .putExtra(EXTRA_ROLE, attrs.role)
            .putExtra(EXTRA_CONTAINER_ID, attrs.containerId)
            .putExtra(EXTRA_SENTRY_ENDPOINT, attrs.sentryEndpoint)
            .putExtra(EXTRA_NONCE, attrs.nonce)
            .putExtra(EXTRA_ROOT_PATH, attrs.rootPath)
        bindService(it, conn, BIND_AUTO_CREATE)
    }

    /**
     * 收割流(ReapContainer):顺扫 512 槽:读内容 → container_id
     * 匹配 → 锁现状仲裁:NB 得手 = 无活 owner(陈旧内容,删除清账
     * 跳过);被持 = 内容即 holder 自陈(构造性:写内容先于自锁,
     * 锁在 ⇒ 内容即真)→ kill(pid, SIGKILL)。零 bind、零
     * status() AIDL、零 AMS、零 /proc/locks(SELinux 拒,已探)。
     */
    private suspend fun reapContainer(containerId: String): Int =
        withContext(Dispatchers.IO) {
            SlotStore.init(filesDir)
            var reaped = 0
            for (slot in 0 until SlotStore.COUNT) {
                val c = SlotStore.readContent(slot) ?: continue
                if (c.containerId != containerId || c.pid <= 0) continue
                if (SlotStore.isFree(slot)) {
                    SlotStore.deleteContent(slot) // 陈旧清账
                    continue
                }
                runCatching {
                    android.os.Process.killProcess(c.pid)
                    reaped++
                    Log.i(TAG, "reap: 槽 $slot pid=${c.pid} ← $containerId")
                }
            }
            reaped
        }

    /**
     * 伴生 spawn 服务(本进程常驻;只服务本进程 Go)。
     *
     * 形态:grpc OkHttpServerBuilder + 自研 unix 域 socket 包
     * (services.uds,纯 JVM:LocalSocket/LocalServerSocket 承载,抽象
     * 命名空间)+ **grpc-kotlin 存根**(`SpawnCoroutineImplBase`
     * suspend handler)。服务面 = buf 生成件(proto 单一事实源,
     * gradle 构建期 `buf generate`——wire 编解码一律生成件,禁手写)。
     */
    protected fun startSpawnServer(name: String): io.grpc.Server {
        val impl = object : SpawnGrpcKt.SpawnCoroutineImplBase() {
            override suspend fun spawn(request: SpawnProto.SpawnReq): SpawnProto.SpawnResp {
                val attrs = attrsOf(request) // oneof 缺 = IllegalState(调用方装配错)
                val (claimed, exhausted) = claimProcess(attrs)
                if (!claimed && !exhausted) {
                    throw io.grpc.Status.UNAVAILABLE
                        .withDescription("claim 未逮(换槽重试)").asException()
                }
                return SpawnProto.SpawnResp.newBuilder()
                    .setExhausted(exhausted)
                    .build()
            }

            override suspend fun reapContainer(request: SpawnProto.ReapReq): SpawnProto.ReapResp {
                val n = runCatching { this@RosettaService.reapContainer(request.containerId) }
                    .getOrDefault(0)
                return SpawnProto.ReapResp.newBuilder().setReaped(n).build()
            }
        }
        return OkHttpServerBuilder
            .forPort(UnixAddress.ofAbstract(name), InsecureServerCredentials.create())
            .socketFactory(UnixServerSocketFactory())
            .addService(impl)
            .build()
    }

    /** SpawnReq oneof → extras 投影(member = sentry 角色)。 */
    private fun attrsOf(req: SpawnProto.SpawnReq): RoleAttrs {
        return when {
            req.hasMember() -> RoleAttrs(
                requestId = req.requestId,
                role = "sentry",
                containerId = req.member.containerId,
                sentryEndpoint = "",
                nonce = "",
                rootPath = "",
            )
            req.hasRendezvous() -> RoleAttrs(
                requestId = req.requestId,
                role = req.rendezvous.role,
                containerId = req.rendezvous.containerId,
                sentryEndpoint = req.rendezvous.sentryEndpoint,
                nonce = req.rendezvous.nonce,
                rootPath = req.rendezvous.rootPath,
            )
            else -> error("SpawnReq: params 空(oneof 未设)")
        }
    }

    /** FGS 装配(内联 + 固定 label;通知合并同组)。 */
    protected fun startFgs(label: String, id: Int) {
        val nm = getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(
            NotificationChannel(CHANNEL, "rosetta 会话",
                NotificationManager.IMPORTANCE_LOW))
        startForeground(id, Notification.Builder(this, CHANNEL)
            .setContentTitle("rosetta 会话运行中")
            .setContentText(label)
            .setGroup(GROUP)
            .setSmallIcon(android.R.drawable.stat_notify_more)
            .build())
    }

    companion object {
        private const val TAG = "SpawnServer"
        private const val CHANNEL = "rosetta.session"
        private const val GROUP = "rosetta.session.group"

        /** bind intent extras 键(spawn oneof 的 JVM 投影;键名单一
         * 事实源 = 本 companion object)。 */
        const val EXTRA_REQUEST_ID = "rosetta.request_id"
        const val EXTRA_ROLE = "rosetta.role"
        const val EXTRA_CONTAINER_ID = "rosetta.container_id"
        const val EXTRA_SENTRY_ENDPOINT = "rosetta.sentry_endpoint"
        const val EXTRA_NONCE = "rosetta.nonce"
        const val EXTRA_ROOT_PATH = "rosetta.root_path"

        /** 进程名 → 槽号(仅 JVM 侧;worker 自锁本槽的推导源)。 */
        internal fun slotOfProcess(procName: String): Int? {
            val i = procName.lastIndexOf(":worker")
            if (i < 0) return null
            val n = procName.substring(i + ":worker".length).toIntOrNull() ?: return null
            return if (n in 0 until SlotStore.COUNT) n else null
        }
    }
}
