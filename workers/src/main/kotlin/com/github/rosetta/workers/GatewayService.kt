/*
 * GatewayService.kt —— 接入层服务(:gateway 进程;worker-lifecycle.md §1)
 *
 * 唯一 manifest 手写实名条目(非 KSP 槽位条目):exported + 自定义
 * dangerous 权限。gateway = 纯接入层(CLI/AIDL 入口 + raft 首启
 * bootstrap 节点),不担任何业务状态;它也会死——其死亡只暂停
 * CLI/AIDL 接入,发现(锚文件)、spawn、编排、运行中容器均不受
 * 影响。职责:
 *   - JVM:伴生 spawn 服务(rosetta.spawn.gateway;Go 侧
 *     CompanionSpawner 同源);
 *   - Go(gomobile 句柄):gateway(发现 = 锚文件;bootstrap/加入
 *     + 集群门面 + runsc 引擎);
 *   - AIDL:IRosettaGateway(OCI 容器 API + runsc 入口;
 *     docs/spec/oci.md §3)。
 * 主进程 bindService 拉起本服务即得接入面;主进程自身零集群认知。
 */
package com.github.rosetta.workers

import android.content.Intent
import android.os.IBinder
import android.os.ParcelFileDescriptor
import android.util.Log
import com.github.rosetta.gobind.bind.Bind
import com.github.rosetta.gobind.bind.Gateway
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch

class GatewayService : RosettaService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var gateway: Gateway? = null

    override fun onCreate() {
        super.onCreate()
        startFgs("gateway", ID)
        /* Go 全链离主线程(与 WorkerService 同拍板:主线程零 Go 触点;
         * libgojni 类初始化 + 阻塞 Start 全在 IO 协程)。主线程只做
         * FGS 事务。 */
        scope.launch {
            startSpawnServer("rosetta.spawn.gateway").start()
            val g = Bind.newGateway(dataDir.absolutePath) /* [R9] dataDir 根:code_cache/box64(dynacache)同源;日志/锚文件随根 */
            gateway = g
            /* Start:发现 = 锚文件(有活 leader = 加入;无 = Bootstrap
             * 自举)→ kratos App.Run(不返回 = 进程寿命体;
             * Signal(SIGKILL) 灭活臂)。gomobile 语义:Go error →
             * Java 异常;阻塞调用在 Dispatchers.IO 协程 = 合法形态。 */
            try {
                g.start()
            } catch (e: Exception) {
                Log.e(TAG, "gateway Start: $e")
            }
        }
    }

    override fun onBind(intent: Intent?): IBinder = object : IRosettaGateway.Stub() {
        /* stdio fd 所有权移交(fd 随行上 leader;detached 后本侧零持)。
         * gomobile 语义:Go int → Java long。 */
        override fun create(
            id: String, specJson: String,
            stdin: ParcelFileDescriptor?,
            stdout: ParcelFileDescriptor?,
            stderr: ParcelFileDescriptor?,
        ): Int {
            val g = gateway ?: return -111
            return g.create(id, specJson, stdin?.detachFd()?.toLong() ?: -1,
                stdout?.detachFd()?.toLong() ?: -1,
                stderr?.detachFd()?.toLong() ?: -1).toInt()
        }

        override fun start(id: String): Int =
            gateway?.startContainer(id)?.toInt() ?: -111

        override fun waitExit(id: String): Int =
            gateway?.waitExit(id)?.toInt() ?: -111

        override fun state(id: String): String =
            gateway?.state(id) ?: ""

        override fun kill(id: String, signo: Int, all: Boolean): Int =
            gateway?.kill(id, signo.toLong(), all)?.toInt() ?: -111

        override fun exec(
            id: String, procJson: String,
            stdin: ParcelFileDescriptor?,
            stdout: ParcelFileDescriptor?,
            stderr: ParcelFileDescriptor?,
        ): Int {
            val g = gateway ?: return -111
            return g.exec(id, procJson, stdin?.detachFd()?.toLong() ?: -1,
                stdout?.detachFd()?.toLong() ?: -1,
                stderr?.detachFd()?.toLong() ?: -1).toInt()
        }

        override fun pause(id: String): Int = gateway?.pause(id)?.toInt() ?: -111

        override fun resume(id: String): Int = gateway?.resume(id)?.toInt() ?: -111

        override fun delete(id: String): Int = gateway?.delete(id)?.toInt() ?: -111

        override fun list(): String = gateway?.list() ?: "[]"

        override fun runsc(
            argv0: String,
            stdin: ParcelFileDescriptor?,
            stdout: ParcelFileDescriptor?,
            stderr: ParcelFileDescriptor?,
        ): Int {
            val g = gateway ?: return -111
            return g.runsc(argv0, stdin?.detachFd()?.toLong() ?: -1,
                stdout?.detachFd()?.toLong() ?: -1,
                stderr?.detachFd()?.toLong() ?: -1).toInt()
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int =
        START_NOT_STICKY

    companion object {
        private const val TAG = "GatewayService"
        private const val ID = 0x7201
    }
}
