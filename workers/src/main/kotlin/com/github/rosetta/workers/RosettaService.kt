/* Android Service 进程的创建、认领和回收；槽位编号只在 JVM 层使用。 */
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

    @Volatile
    private var spawnServer: io.grpc.Server? = null
    private var destroyed = false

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

    /** 等待 worker 接管所有权锁并写入内容的时间。 */
    private val contentWaitMs = 15_000L

    /** 认领锁串行化同槽点火；所有权锁由新进程持有到退出。 */
    private suspend fun claimProcess(attrs: RoleAttrs): Pair<Boolean, Boolean> =
        withContext(Dispatchers.IO) {
            claimMutex.withLock {
                SlotStore.init(filesDir)
                var retryable = false
                for (slot in 0 until SlotStore.COUNT) {
                    val lock = SlotStore.tryClaimLock(slot)
                    if (lock == null) {
                        retryable = true
                        continue
                    }
                    try {
                        if (!SlotStore.isOwnerFree(slot)) continue
                        retryable = true
                        // 写入者先持有所有权锁，所以空锁下的旧内容可以清理。
                        SlotStore.deleteContent(slot)
                        if (!bindForClaim(slot, attrs)) continue
                        if (SlotStore.awaitContent(slot, attrs.requestId, contentWaitMs)) {
                            return@withLock true to false
                        }
                        Log.w(TAG, "槽 $slot 未交接给请求 ${attrs.requestId}")
                    } finally {
                        lock.release()
                    }
                }
                return@withLock false to !retryable
            }
        }

    /** 点火 bind:触发进程创建并交付 extras(唯一用途;进程自起
     * 保寿命,binding 不承重)。 */
    private fun bindForClaim(slot: Int, attrs: RoleAttrs): Boolean {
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
        return bindService(it, conn, BIND_AUTO_CREATE)
    }

    /** 在认领锁内复核内容和所有权，再回收属于指定容器的进程。 */
    private suspend fun reapContainer(containerId: String): Int =
        withContext(Dispatchers.IO) {
            SlotStore.init(filesDir)
            var reaped = 0
            for (slot in 0 until SlotStore.COUNT) {
                if (SlotStore.readContent(slot)?.containerId != containerId) continue
                val claim = SlotStore.awaitClaimLock(slot, contentWaitMs) ?: continue
                try {
                    val c = SlotStore.readContent(slot) ?: continue
                    if (c.containerId != containerId || c.pid <= 0) continue
                    if (SlotStore.isOwnerFree(slot)) {
                        SlotStore.deleteContent(slot)
                        continue
                    }
                    runCatching { android.os.Process.killProcess(c.pid) }
                        .onSuccess {
                            reaped++
                            Log.i(TAG, "reap: 槽 $slot pid=${c.pid} ← $containerId")
                        }
                        .onFailure { Log.w(TAG, "回收槽 $slot 失败", it) }
                } finally {
                    claim.release()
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
    @Synchronized
    protected fun startSpawnServer(name: String) {
        check(!destroyed) { "Service 已销毁" }
        check(spawnServer == null) { "伴生 spawn 服务已启动" }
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
        val server = OkHttpServerBuilder
            .forPort(UnixAddress.ofAbstract(name), InsecureServerCredentials.create())
            .socketFactory(UnixServerSocketFactory())
            .addService(impl)
            .build()
        server.start()
        spawnServer = server
    }

    @Synchronized
    override fun onDestroy() {
        destroyed = true
        spawnServer?.shutdownNow()
        spawnServer = null
        super.onDestroy()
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
