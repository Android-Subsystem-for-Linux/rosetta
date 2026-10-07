package com.github.rosetta.workers

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Intent
import android.os.IBinder
import android.util.Log
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.WorkerInfo
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/** The sole product FGS. Management is entirely Kotlin/Room. */
class SupervisorService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val readyGate = CompletableDeferred<Unit>()
    @Volatile private var coordinator: SupervisorCoordinator? = null
    private lateinit var host: WorkerBindings
    private lateinit var platform: HostPlatform

    internal suspend fun awaitReady() = readyGate.await()
    private fun requireCoordinator() = coordinator ?: error("supervisor 未就绪")

    override fun onCreate() {
        super.onCreate()
        startFgs()
        host = WorkerBindings(this)
        platform = HostPlatform(this)
        scope.launch {
            var database: RosettaDatabase? = null
            try {
                val opened = RosettaDatabase.open(applicationContext)
                database = opened
                val manager = SupervisorCoordinator(applicationContext, host, opened, platform)
                host.supervisor = manager
                manager.recover()
                coordinator = manager
                readyGate.complete(Unit)
                Log.i(TAG, "Kotlin supervisor 就绪")
            } catch (error: Throwable) {
                database?.close()
                readyGate.completeExceptionally(error)
                Log.e(TAG, "supervisor 启动失败", error)
            }
        }
    }

    private fun startFgs() {
        val notifications = getSystemService(NotificationManager::class.java)
        notifications.createNotificationChannel(NotificationChannel(CHANNEL, "rosetta 会话", NotificationManager.IMPORTANCE_LOW))
        startForeground(ID, Notification.Builder(this, CHANNEL)
            .setContentTitle("rosetta 会话运行中").setContentText("supervisor")
            .setGroup(GROUP).setSmallIcon(android.R.drawable.stat_notify_more).build())
    }

    internal fun createContainerLocal(params: ContainerParams): IContainer = requireCoordinator().createContainer(params)
    internal fun getContainerLocal(id: String): IContainer? = requireCoordinator().getContainer(id)
    internal fun listContainersLocal(): List<ContainerInfo> = requireCoordinator().listContainers()

    override fun onBind(intent: Intent?): IBinder = rootBinder
    private val rootBinder = object : ISupervisor.Stub() {
        override fun createContainer(params: ContainerParams): IContainer = createContainerLocal(params)
        override fun getContainer(containerId: String): IContainer? = getContainerLocal(containerId)
        override fun listContainers(): MutableList<ContainerInfo> = listContainersLocal().toMutableList()
        override fun listWorkers(): MutableList<WorkerInfo> = requireCoordinator().listWorkers().toMutableList()
        override fun killWorker(workerId: String) = requireCoordinator().killWorker(workerId)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val port = intent?.getIntExtra(EXTRA_EDGE_PORT, 0) ?: 0
        val token = intent?.getStringExtra(EXTRA_EDGE_TOKEN)
        if (port > 0 && !token.isNullOrEmpty()) RunscBridge(this, port, token).attach(scope)
        return START_STICKY
    }

    override fun onDestroy() {
        scope.cancel()
        if (::platform.isInitialized) platform.close()
        if (::host.isInitialized) host.close()
        coordinator?.close()
        super.onDestroy()
    }

    companion object {
        private const val TAG = "SupervisorService"
        private const val ID = 0x7201
        private const val CHANNEL = "rosetta.session"
        private const val GROUP = "rosetta.session.group"
        const val EXTRA_EDGE_PORT = "rosetta.edge.port"
        const val EXTRA_EDGE_TOKEN = "rosetta.edge.token"
    }
}
