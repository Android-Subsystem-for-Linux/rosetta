package com.github.asl.process

import android.app.ForegroundServiceStartNotAllowedException
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.ComponentName
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import android.util.Log
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeInfo
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.NamedEmployee
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.startup.StartupEngine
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
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/** The sole product FGS: it owns the Employee process tree and nothing else. */
@AndroidEntryPoint
class SupervisorService : LifecycleService() {
    @Inject lateinit var startupEngine: StartupEngine

    @Inject lateinit var factories: EmployeeFactoryRegistry

    @Inject lateinit var slotHandoff: EmployeeSlotHandoff

    private val scope by lazy { CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO) }
    private val notificationConfig: SupervisorNotificationConfig by lazy {
        val providers = ApkServiceLoader.load(SupervisorNotificationConfig::class.java)
        check(providers.size <= 1) {
            "Expected at most one SupervisorNotificationConfig provider, found " +
                providers.map { it.javaClass.name }
        }
        providers.firstOrNull() ?: defaultNotificationConfig()
    }
    private val channelReady = AtomicBoolean(false)
    private val fgsController by lazy {
        SupervisorFgsController(scope, introspectLeasableFgsMask(), ::applyForegroundTypeMask)
    }
    private val tree = CompletableDeferred<EmployeeTree>()
    private val cleanedUp = AtomicBoolean(false)
    private lateinit var employees: EmployeeManager
    private var startJob: Job? = null
    private var shutdownJob: Job? = null

    @Volatile private var openedDatabase: SupervisorDatabase? = null

    // Startup owns partially created managers and must report failure to every waiter.
    override fun onCreate() {
        super.onCreate()
        val priorShutdown = synchronized(shutdownLock) { pendingShutdown }
        startJob = scope.launch {
            try {
                priorShutdown?.join()
                val opened = startupEngine.awaitTask<SupervisorDatabase>(
                    SupervisorStartupTasks.TASK_DATABASE,
                )
                openedDatabase = opened
                employees = EmployeeManager(
                    this@SupervisorService,
                    opened.employeeStore(factories),
                    scope,
                    slotHandoff,
                )
                val created = EmployeeTree(
                    employees,
                    opened,
                    scope,
                    factories,
                    fgsController,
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
                    triggerShutdown(awaitStartup = false)
                } finally {
                    stopSelf()
                }
            }
        }
    }

    @Suppress("DEPRECATION") // Flags-based getServiceInfo overload requires API 33+.
    private fun introspectLeasableFgsMask(): Int {
        val declared = runCatching {
            packageManager.getServiceInfo(ComponentName(this, javaClass), 0).foregroundServiceType
        }.onFailure { error ->
            Log.w(TAG, "Failed to introspect SupervisorService foregroundServiceType", error)
        }.getOrDefault(0)
        val baseMask = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        } else {
            FGS_TYPE_SPECIAL_USE_BIT
        }
        return declared and baseMask.inv()
    }

    private fun defaultNotificationConfig(): SupervisorNotificationConfig =
        object : SupervisorNotificationConfig {
            override val channelName: String = getString(R.string.notification_channel_name)
            override val channelDescription: String =
                getString(R.string.notification_channel_description)
            override val notificationTitle: String = getString(R.string.notification_title)
            override val notificationText: String = getString(R.string.notification_text)
            override val smallIconRes: Int = R.drawable.ic_notification_key
            override val accentColorArgb: Int? = null
        }

    private fun buildNotification(): Notification {
        val config = notificationConfig
        if (channelReady.compareAndSet(false, true)) {
            val notifications = getSystemService(NotificationManager::class.java)
            notifications.createNotificationChannel(
                NotificationChannel(
                    CHANNEL,
                    config.channelName,
                    NotificationManager.IMPORTANCE_LOW,
                ).apply {
                    description = config.channelDescription
                    setShowBadge(false)
                    setSound(null, null)
                    enableVibration(false)
                },
            )
        }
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
        val builder = Notification.Builder(this, CHANNEL)
            .setContentTitle(config.notificationTitle)
            .setContentText(config.notificationText)
            .setStyle(Notification.BigTextStyle().bigText(config.notificationText))
            .setSmallIcon(config.smallIconRes)
            .setContentIntent(openApp)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setShowWhen(false)
        config.accentColorArgb?.let(builder::setColor)
        return builder.build()
    }

    private fun applyForegroundTypeMask(leasedMask: Int): Boolean {
        val notification = buildNotification()
        return try {
            // Always use the 3-arg API (available since minSdk 29) with an explicit type bitmask;
            // the 2-arg overload implicitly passes FOREGROUND_SERVICE_TYPE_MANIFEST (-1), which
            // activates all manifest-declared types (camera, microphone, etc.) on API 29-33.
            startForeground(
                ID,
                notification,
                resolveForegroundServiceType(Build.VERSION.SDK_INT, leasedMask),
            )
            true
        } catch (error: SecurityException) {
            Log.w(TAG, "FGS typeMask 0x${leasedMask.toString(16)} rejected", error)
            false
        } catch (error: IllegalStateException) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S &&
                error is ForegroundServiceStartNotAllowedException
            ) {
                Log.w(
                    TAG,
                    "FGS typeMask 0x${leasedMask.toString(16)} disallowed in background",
                    error,
                )
                false
            } else {
                throw error
            }
        }
    }

    override fun onBind(intent: Intent): IBinder {
        super.onBind(intent)
        return rootBinder
    }

    private val rootBinder: IBinder by lazy {
        SupervisorBinder.asBinder(
            object : Supervisor {
                override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
                    tree.await().spawn(request, null)

                override suspend fun find(name: String): NamedEmployee? = tree.await().find(name)

                override suspend fun listEmployees(): List<EmployeeInfo> = tree.await().list()

                override suspend fun stopEmployee(id: EmployeeId) {
                    tree.await().stop(id)
                }
            },
            scope,
        )
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        super.onStartCommand(intent, flags, startId)
        // A bound instance may receive another foreground start without onCreate.
        fgsController.ensureForeground()
        return START_STICKY
    }

    override fun onDestroy() {
        fgsController.close()
        triggerShutdown(awaitStartup = true)
        super.onDestroy()
    }

    private fun triggerShutdown(awaitStartup: Boolean) {
        synchronized(shutdownLock) {
            if (shutdownJob != null) return
            val previous = pendingShutdown
            val job = lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
                withContext(NonCancellable + Dispatchers.IO) {
                    previous?.join()
                    closeManagers(awaitStartup = awaitStartup)
                }
            }
            shutdownJob = job
            pendingShutdown = job
            job.invokeOnCompletion {
                synchronized(shutdownLock) {
                    if (pendingShutdown === job) pendingShutdown = null
                }
            }
        }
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
                    try {
                        tree.await()
                    } catch (e: CancellationException) {
                        throw e
                    } catch (_: Throwable) {
                        null
                    }
                } else {
                    null
                }
                if (currentTree != null) {
                    currentTree.use { _ ->
                        if (::employees.isInitialized) employees.close()
                    }
                } else {
                    if (::employees.isInitialized) employees.close()
                    val db = openedDatabase
                        ?: startupEngine.getCompletedOrNull<SupervisorDatabase>(
                            SupervisorStartupTasks.TASK_DATABASE,
                        )
                    db?.close()
                }
            }
        }.onFailure { error -> Log.e(TAG, "Supervisor shutdown failed", error) }
        startupEngine.invalidate(SupervisorStartupTasks.TASK_DATABASE)
    }

    companion object {
        private val shutdownLock = Any()
        private var pendingShutdown: Job? = null
        private val SHUTDOWN_TIMEOUT = 30.seconds
        private const val TAG = "SupervisorService"
        private const val ID = 0x7201
        private const val CHANNEL = "asl.session"
        private const val FGS_TYPE_SPECIAL_USE_BIT = 1 shl 30

        // FOREGROUND_SERVICE_TYPE_NONE is the explicit 0 mask on API 29-33.
        @Suppress("DEPRECATION")
        internal fun resolveForegroundServiceType(sdkInt: Int, leasedMask: Int): Int =
            if (sdkInt >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                FGS_TYPE_SPECIAL_USE_BIT or leasedMask
            } else if (leasedMask != 0) {
                leasedMask
            } else {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE
            }
    }
}
