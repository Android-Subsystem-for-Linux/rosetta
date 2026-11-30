package com.github.rosetta.core

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Binder
import android.os.IBinder
import android.os.Process
import android.provider.Settings
import android.util.Log
import androidx.lifecycle.lifecycleScope
import com.github.rosetta.core.parcel.NamedWorker
import com.github.rosetta.core.parcel.SpawnedWorker
import com.github.rosetta.core.parcel.WorkerId
import com.github.rosetta.core.parcel.WorkerInfo
import com.github.rosetta.core.parcel.WorkerRequest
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

/** The sole product FGS: it owns the Worker process tree and nothing else. */
class SupervisorService : ComponentService() {
    private val scope by lazy { CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO) }
    private val readyGate = CompletableDeferred<Unit>()
    private val notificationResources by lazy {
        checkNotNull(
            packageManager.getServiceInfo(
                ComponentName(this, SupervisorService::class.java),
                PackageManager.GET_META_DATA,
            ).metaData,
        ) { "Supervisor notification resources are missing from the service manifest" }
    }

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
                val created = WorkerTree(applicationContext, workers, opened, scope)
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
                notificationText("channel_name"),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = notificationText("channel_description")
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
                .setContentTitle(notificationText("title"))
                .setContentText(notificationText("text"))
                .setStyle(Notification.BigTextStyle().bigText(notificationText("expanded_text")))
                .setSmallIcon(notificationResource("icon"))
                .setColor(getColor(notificationResource("color")))
                .setContentIntent(openApp)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .build(),
        )
    }

    private fun notificationResource(name: String): Int =
        notificationResources.getInt("com.github.rosetta.core.notification.$name")

    private fun notificationText(name: String): String = getString(notificationResource(name))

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
