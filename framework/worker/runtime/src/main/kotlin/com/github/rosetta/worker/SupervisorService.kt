package com.github.rosetta.worker

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.startup.StartupEngine
import com.github.rosetta.worker.parcel.NamedWorker
import com.github.rosetta.worker.parcel.SpawnedWorker
import com.github.rosetta.worker.parcel.WorkerId
import com.github.rosetta.worker.parcel.WorkerInfo
import com.github.rosetta.worker.parcel.WorkerRequest
import dagger.hilt.android.AndroidEntryPoint
import java.util.concurrent.atomic.AtomicBoolean
import javax.inject.Inject
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** The sole product FGS: it owns the Worker process tree and nothing else. */
@AndroidEntryPoint
class SupervisorService : ComponentService() {
    @Inject lateinit var startupEngine: StartupEngine

    @Inject lateinit var roles: RoleFactoryRegistry

    private val scope by lazy { CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO) }
    private val tree = CompletableDeferred<WorkerTree>()
    private val cleanedUp = AtomicBoolean(false)
    private lateinit var workers: WorkerManager
    private var startJob: Job? = null

    @Volatile private var openedDatabase: SupervisorDatabase? = null

    // Startup owns partially created managers and must report failure to every waiter.
    @Suppress("TooGenericExceptionCaught")
    override fun onCreate() {
        super.onCreate()
        startJob = scope.launch {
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
                openedDatabase = opened
                workers = WorkerManager(
                    this@SupervisorService,
                    opened.workerStore(roles),
                    scope,
                )
                val created = WorkerTree(
                    applicationContext,
                    workers,
                    opened,
                    scope,
                    roles,
                )
                created.recover()
                tree.complete(created)
                Log.i(TAG, "Kotlin supervisor 就绪")
                created.startPersistent()
            } catch (cancel: CancellationException) {
                tree.completeExceptionally(cancel)
                throw cancel
            } catch (error: Throwable) {
                tree.completeExceptionally(error)
                Log.e(TAG, "supervisor 启动失败", error)
                try {
                    withContext(NonCancellable) { closeManagers(awaitStartup = false) }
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
        val notification = Notification.Builder(this, CHANNEL)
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
            .build()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            startForeground(ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
        } else {
            startForeground(ID, notification)
        }
    }

    override fun onBind(intent: Intent?): IBinder = rootBinder

    private val rootBinder: IBinder by lazy {
        SupervisorBinder.asBinder(
            object : Supervisor {
                override suspend fun spawn(request: WorkerRequest): SpawnedWorker =
                    tree.await().spawn(request, null)

                override suspend fun find(name: String): NamedWorker? = tree.await().find(name)

                override suspend fun listWorkers(): List<WorkerInfo> = tree.await().list()

                override suspend fun stopWorker(id: WorkerId) {
                    tree.await().stop(id)
                }
            },
            scope,
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // A bound instance may receive another foreground start without onCreate.
        startFgs()
        return START_STICKY
    }

    override fun onDestroy() {
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeManagers(awaitStartup = true) }
        }
        super.onDestroy()
    }

    private suspend fun closeManagers(awaitStartup: Boolean) {
        if (awaitStartup) {
            runCatching {
                withTimeout(SHUTDOWN_TIMEOUT) { startJob?.cancelAndJoin() }
            }.onFailure { error -> Log.e(TAG, "Waiting for supervisor startup failed", error) }
        }
        if (!cleanedUp.compareAndSet(false, true)) return
        runCatching {
            withTimeout(SHUTDOWN_TIMEOUT) {
                val currentTree = if (tree.isCompleted && !tree.isCancelled) {
                    runCatching { tree.await() }.getOrNull()
                } else {
                    null
                }
                if (currentTree != null) {
                    currentTree.use { _ ->
                        if (::workers.isInitialized) workers.close()
                    }
                } else {
                    if (::workers.isInitialized) workers.close()
                    openedDatabase?.close()
                }
            }
        }.onFailure { error -> Log.e(TAG, "Supervisor shutdown failed", error) }
        startupEngine.invalidate(
            SupervisorStartupTasks.TASK_DATABASE,
            SupervisorStartupTasks.TASK_ASSET_CLEANUP,
        )
    }

    companion object {
        private val SHUTDOWN_TIMEOUT = 30.seconds
        private const val TAG = "SupervisorService"
        private const val ID = 0x7201
        private const val CHANNEL = "rosetta.session"
    }
}
