/*
 * RunscEdgeService.kt —— 仅在 debug 构建启用的接入边门铃服务。
 *
 * onStartCommand(收端口)= 门铃:bindService GatewayService(同 uid
 * 免权限)+ runEdgeAttach 边缘 worker(协程,纯管道)。无 attach 的
 * 门铃空响自收(超时未 Attach = cli 侧放弃,worker 等不到流自然
 * 终结)。FGS 寿命锚:服务存活期 = Attach 会话期。
 */
package com.github.rosetta.workers

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.IBinder
import android.util.Log
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel

class RunscEdgeService : RosettaService() {

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    @Volatile
    private var gateway: IRosettaGateway? = null

    /* 门铃早于 bind 完成时只保留最新端口，连接后再启动会话。 */
    @Volatile
    private var pendingPort: Int = -1

    private val conn = object : android.content.ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            gateway = IRosettaGateway.Stub.asInterface(service)
            val p = pendingPort
            if (p > 0) {
                pendingPort = -1
                scope.runEdgeAttach(p, IRosettaGateway.Stub.asInterface(service))
            }
        }

        override fun onServiceDisconnected(name: ComponentName) {
            gateway = null
        }
    }

    override fun onCreate() {
        super.onCreate()
        startFgs("runsc-edge", ID)
        // 同进程(:gateway)直绑 GatewayService(同 uid 免权限)。
        bindService(Intent("com.github.rosetta.ADMIN").setPackage(packageName),
            conn, Context.BIND_AUTO_CREATE)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val port = intent?.getIntExtra("rosetta.edge.port", -1) ?: -1
        if (port <= 0) {
            return START_NOT_STICKY // 门铃空响自收
        }
        val a = gateway
        if (a == null) {
            pendingPort = port
            return START_STICKY
        }
        scope.runEdgeAttach(port, a)
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }

    companion object {
        private const val TAG = "RunscEdgeService"
        private const val ID = 0x7202
    }
}
