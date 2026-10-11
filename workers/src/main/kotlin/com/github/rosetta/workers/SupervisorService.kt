package com.github.rosetta.workers

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Process
import android.provider.Settings
import android.util.Log
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerInfo
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** The sole product FGS. Management is entirely Kotlin/Room. */
class SupervisorService : ComponentService() {
    private val scope by lazy { CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO) }
    private val readyGate = CompletableDeferred<Unit>()

    @Volatile
    private var coordinator: SupervisorCoordinator? = null
    private lateinit var workers: WorkerManager

    internal suspend fun awaitReady() = readyGate.await()
    private suspend fun requireCoordinator(): SupervisorCoordinator {
        readyGate.await()
        return requireNotNull(coordinator)
    }

    // Startup owns partially created managers and must report failure to every waiter.
    @Suppress("TooGenericExceptionCaught")
    override fun onCreate() {
        super.onCreate()
        startFgs()
        scope.launch {
            var database: RosettaDatabase? = null
            try {
                val opened = RosettaDatabase.open(applicationContext)
                database = opened
                opened.enterDeviceBoot(
                    Settings.Global.getInt(contentResolver, Settings.Global.BOOT_COUNT),
                )
                workers = WorkerManager(
                    this@SupervisorService,
                    opened.workerStore(),
                    scope,
                )
                val manager = SupervisorCoordinator(applicationContext, workers, opened, scope)
                manager.recover()
                coordinator = manager
                readyGate.complete(Unit)
                Log.i(TAG, "Kotlin supervisor 就绪")
            } catch (error: Throwable) {
                readyGate.completeExceptionally(error)
                Log.e(TAG, "supervisor 启动失败", error)
                try {
                    withContext(NonCancellable) {
                        if (::workers.isInitialized) workers.close()
                        database?.close()
                    }
                } finally {
                    stopSelf()
                }
            }
        }
    }

    private fun startFgs() {
        val notifications = getSystemService(NotificationManager::class.java)
        notifications.createNotificationChannel(
            NotificationChannel(CHANNEL, "rosetta 会话", NotificationManager.IMPORTANCE_LOW),
        )
        startForeground(
            ID,
            Notification.Builder(this, CHANNEL)
                .setContentTitle("rosetta 会话运行中").setContentText("supervisor")
                .setGroup(GROUP).setSmallIcon(android.R.drawable.stat_notify_more).build(),
        )
    }

    internal suspend fun createContainerLocal(params: ContainerParams): IContainer =
        requireCoordinator().createContainer(params)

    internal suspend fun getContainerLocal(id: String): IContainer? =
        requireCoordinator().getContainer(id)

    internal suspend fun listContainersLocal(): List<ContainerInfo> =
        requireCoordinator().listContainers()

    internal suspend fun listWorkersLocal(): List<WorkerInfo> = requireCoordinator().listWorkers()

    override fun onBind(intent: Intent?): IBinder = rootBinder

    // Capture Android's caller identity on the Binder thread before entering coroutines.
    private fun <T> fromBinder(action: suspend () -> T): T {
        checkCaller()
        return runBlocking(scope.coroutineContext) { action() }
    }

    private val rootBinder = object : ISupervisor.Stub() {
        override fun createContainer(params: ContainerParams): IContainer =
            fromBinder { createContainerLocal(params) }

        override fun getContainer(containerId: String): IContainer? =
            fromBinder { getContainerLocal(containerId) }

        override fun listContainers(): MutableList<ContainerInfo> = fromBinder {
            listContainersLocal().toMutableList()
        }

        override fun listWorkers(): MutableList<WorkerInfo> = fromBinder {
            listWorkersLocal().toMutableList()
        }

        override fun stopWorker(id: WorkerId) = fromBinder {
            requireCoordinator().stopWorker(id)
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val port = intent?.getIntExtra(EXTRA_EDGE_PORT, 0) ?: 0
        val token = intent?.getStringExtra(EXTRA_EDGE_TOKEN)
        if (port > 0 &&
            !token.isNullOrEmpty()
        ) {
            RunscEdge(this, port, token).attach(scope)
        }
        return START_STICKY
    }

    override fun onDestroy() {
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeManagers() }
        }
        super.onDestroy()
    }

    private suspend fun closeManagers() {
        runCatching {
            withTimeout(SHUTDOWN_TIMEOUT) {
                try {
                    if (::workers.isInitialized) workers.close()
                } finally {
                    coordinator?.close()
                }
            }
        }.onFailure { error -> Log.e(TAG, "Supervisor shutdown failed", error) }
    }

    companion object {
        /** Supervisor 的 Binder 入口只接受本应用、adb shell 与 root。须在 Binder 线程调用。 */
        internal fun checkCaller() {
            val uid = Binder.getCallingUid()
            check(uid == Process.myUid() || uid == SHELL_UID || uid == 0)
        }

        private val SHUTDOWN_TIMEOUT = 30.seconds
        private const val SHELL_UID = 2000 // Public SDK field starts at API 29.
        private const val TAG = "SupervisorService"
        private const val ID = 0x7201
        private const val CHANNEL = "rosetta.session"
        private const val GROUP = "rosetta.session.group"
        const val EXTRA_EDGE_PORT = "rosetta.edge.port"
        const val EXTRA_EDGE_TOKEN = "rosetta.edge.token"
    }
}
