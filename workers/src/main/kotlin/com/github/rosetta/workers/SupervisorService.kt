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
import com.github.rosetta.proto.hosted.Features
import com.github.rosetta.workers.parcel.ContainerInfo
import com.github.rosetta.workers.parcel.ContainerParams
import com.github.rosetta.workers.parcel.ParcelProtobufMessage
import com.github.rosetta.workers.parcel.WorkerId
import com.github.rosetta.workers.parcel.WorkerInfo
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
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
    private val plugins = CompletableDeferred<Map<String, HostedPlugin>>()

    private class HostedPlugin(val plugin: SupervisorPlugin, val endpoint: Deferred<IBinder>)

    private suspend fun requireCoordinator(): SupervisorCoordinator {
        readyGate.await()
        return requireNotNull(coordinator)
    }

    // Plugins start after recovery, each on its own; a failed plugin only fails its own lookups.
    private fun startPlugins() {
        val loaded = ApkServiceLoader.load(this, SupervisorPlugin::class.java)
        val hosted = buildMap {
            for (plugin in loaded) {
                val endpoint = scope.async { plugin.start(applicationContext, rootBinder) }
                endpoint.invokeOnCompletion { error ->
                    if (error != null) Log.e(TAG, "Supervisor 插件 ${plugin.name} 启动失败", error)
                }
                check(put(plugin.name, HostedPlugin(plugin, endpoint)) == null) {
                    "Duplicate SupervisorPlugin: ${plugin.name}"
                }
            }
        }
        plugins.complete(hosted)
    }

    private suspend fun closePlugins() {
        if (!plugins.isCompleted) return
        for ((name, hosted) in plugins.await()) {
            if (!hosted.endpoint.isCompleted) hosted.endpoint.cancelAndJoin()
            if (hosted.endpoint.isCancelled) continue
            runCatching { hosted.endpoint.await() }.onSuccess {
                runCatching { hosted.plugin.close() }
                    .onFailure { error -> Log.e(TAG, "Supervisor 插件 $name 关闭失败", error) }
            }
        }
    }

    // Startup owns partially created managers and must report failure to every waiter.
    @Suppress("TooGenericExceptionCaught")
    override fun onCreate() {
        super.onCreate()
        startFgs()
        scope.launch {
            var database: SupervisorDatabase? = null
            try {
                val opened = SupervisorDatabase.open(applicationContext)
                database = opened
                opened.enterDeviceBoot(
                    Settings.Global.getInt(contentResolver, Settings.Global.BOOT_COUNT),
                )
                workers = WorkerManager(
                    this@SupervisorService,
                    opened.workerStore(applicationContext),
                    scope,
                )
                val manager = SupervisorCoordinator(applicationContext, workers, opened, scope)
                manager.recover()
                coordinator = manager
                readyGate.complete(Unit)
                Log.i(TAG, "Kotlin supervisor 就绪")
                startPlugins()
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

    override fun onBind(intent: Intent?): IBinder = rootBinder

    // Capture Android's caller identity on the Binder thread before entering coroutines.
    private fun <T> fromBinder(action: suspend () -> T): T {
        checkCaller()
        return runBlocking(scope.coroutineContext) { action() }
    }

    private val rootBinder = object : ISupervisor.Stub() {
        override fun createContainer(params: ContainerParams): IContainer =
            fromBinder { requireCoordinator().createContainer(params) }

        override fun getContainer(containerId: String): IContainer? =
            fromBinder { requireCoordinator().getContainer(containerId) }

        override fun listContainers(): MutableList<ContainerInfo> = fromBinder {
            requireCoordinator().listContainers().toMutableList()
        }

        override fun listPlatforms(): MutableList<String> = fromBinder {
            mutableListOf("systrap")
        }

        override fun features(): ParcelProtobufMessage<Features> = fromBinder { FEATURES }

        override fun listWorkers(): MutableList<WorkerInfo> = fromBinder {
            requireCoordinator().listWorkers().toMutableList()
        }

        override fun stopWorker(id: WorkerId) = fromBinder {
            requireCoordinator().stopWorker(id)
        }

        override fun plugin(name: String): IBinder = fromBinder {
            requireCoordinator()
            val hosted = requireNotNull(plugins.await()[name]) { "未知的 Supervisor 插件: $name" }
            hosted.endpoint.await()
        }
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // A bound instance may receive another foreground start without onCreate.
        startFgs()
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
                closePlugins()
                coordinator.use { _ ->
                    if (::workers.isInitialized) workers.close()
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
        private val FEATURES = ParcelProtobufMessage(
            Features.newBuilder()
                .setOciVersionMin("1.0.0")
                .setOciVersionMax("1.0.2")
                .addAllMountOptions(listOf("ro", "rw"))
                .addAllLinuxNamespaces(listOf("ipc", "mount", "network", "pid", "uts"))
                .build(),
        )
    }
}
