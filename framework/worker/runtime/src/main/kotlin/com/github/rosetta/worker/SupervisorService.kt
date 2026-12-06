package com.github.rosetta.worker

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.os.Binder
import android.os.IBinder
import android.os.Process
import android.util.Log
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.startup.StartupEngine
import com.github.rosetta.worker.parcel.NamedWorker
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerRequest
import dagger.hilt.android.AndroidEntryPoint
import javax.inject.Inject
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** The sole product FGS: it owns the Worker process tree and nothing else. */
@AndroidEntryPoint
class SupervisorService : ComponentService() {
    @Inject lateinit var startupEngine: StartupEngine

    @Inject lateinit var roles: RoleFactoryRegistry

    private val scope by lazy { CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO) }
    private val readyGate = CompletableDeferred<Unit>()

    @Volatile
    private var tree: WorkerTree? = null
    private lateinit var workers: WorkerManager

    private suspend fun requireTree(): WorkerTree {
        readyGate.await()
        return requireNotNull(tree)
    }

    // Startup owns partially created managers and must report failure to every waiter.
    @Suppress("TooGenericExceptionCaught")
    override fun onCreate() {
        super.onCreate()
        startFgs()
        scope.launch {
            var database: SupervisorDatabase? = null
            try {
                val opened = coroutineScope {
                    val db = async {
                        startupEngine.awaitTask<SupervisorDatabase>(
                            SupervisorStartupTasks.TASK_DATABASE,
                        )
                    }
                    val cleanup = async {
                        startupEngine.awaitTask<Unit>(SupervisorStartupTasks.TASK_ASSET_CLEANUP)
                    }
                    cleanup.await()
                    db.await()
                }
                database = opened
                workers = WorkerManager(
                    this@SupervisorService,
                    opened.workerStore(roles),
                    scope,
                    roles,
                )
                val created = WorkerTree(
                    applicationContext,
                    workers,
                    opened,
                    scope,
                    roles,
                )
                created.recover()
                tree = created
                readyGate.complete(Unit)
                Log.i(TAG, "Kotlin supervisor 就绪")
                created.startPersistent()
            } catch (error: Throwable) {
                readyGate.completeExceptionally(error)
                Log.e(TAG, "supervisor 启动失败", error)
                try {
                    withContext(NonCancellable) {
                        if (::workers.isInitialized) workers.close()
                        database?.close()
                        startupEngine.invalidate(
                            SupervisorStartupTasks.TASK_DATABASE,
                            SupervisorStartupTasks.TASK_ASSET_CLEANUP,
                        )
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
            NotificationChannel(
                CHANNEL,
                getString(R.string.notification_channel_name),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = getString(R.string.notification_channel_description)
                setShowBadge(false)
                setSound(null, null)
                enableVibration(false)
            },
        )
        val openApp = packageManager.getLaunchIntentForPackage(packageName)?.apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_SINGLE_TOP)
        }?.let { intent ->
            PendingIntent.getActivity(
                this,
                0,
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        }
        startForeground(
            ID,
            Notification.Builder(this, CHANNEL)
                .setContentTitle(getString(R.string.notification_title))
                .setContentText(getString(R.string.notification_text))
                .setStyle(
                    Notification.BigTextStyle()
                        .bigText(getString(R.string.notification_expanded_text)),
                )
                .setSmallIcon(R.drawable.ic_notification_key)
                .setColor(getColor(R.color.notification_color))
                .setContentIntent(openApp)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .build(),
        )
    }

    override fun onBind(intent: Intent?): IBinder = rootBinder

    // Capture Android's caller identity on the Binder thread before entering coroutines.
    private fun <T> fromBinder(action: suspend () -> T): T {
        checkCaller()
        return runBlocking(scope.coroutineContext) { action() }
    }

    private val rootBinder = object : ISupervisor.Stub() {
        override fun spawn(request: WorkerRequest): SpawnedWorker =
            fromBinder { requireTree().spawn(request, null) }

        override fun find(name: String): NamedWorker? = fromBinder { requireTree().find(name) }

        override fun listWorkers(): MutableList<WorkerInfo> = fromBinder {
            requireTree().list().toMutableList()
        }

        override fun stopWorker(id: WorkerId) = fromBinder { requireTree().stop(id) }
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
                tree.use { _ ->
                    if (::workers.isInitialized) workers.close()
                }
            }
        }.onFailure { error -> Log.e(TAG, "Supervisor shutdown failed", error) }
        startupEngine.invalidate(
            SupervisorStartupTasks.TASK_DATABASE,
            SupervisorStartupTasks.TASK_ASSET_CLEANUP,
        )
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
    }
}
