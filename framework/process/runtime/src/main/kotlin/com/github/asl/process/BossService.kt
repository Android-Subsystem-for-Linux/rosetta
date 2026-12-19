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
class BossService : LifecycleService() {
    @Inject lateinit var startupEngine: StartupEngine

    @Inject lateinit var trades: TradeFactoryRegistry

    private val scope by lazy { CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO) }
    private val fgsController by lazy {
        BossFgsController(scope, introspectLeasableFgsMask(), ::applyForegroundTypeMask)
    }
    private val tree = CompletableDeferred<EmployeeTree>()
    private val cleanedUp = AtomicBoolean(false)
    private lateinit var employees: EmployeeManager
    private var startJob: Job? = null

    @Volatile private var openedDatabase: BossDatabase? = null

    // Startup owns partially created managers and must report failure to every waiter.
    @Suppress("TooGenericExceptionCaught")
    override fun onCreate() {
        super.onCreate()
        startJob = scope.launch {
            try {
                val opened = startupEngine.awaitTask<BossDatabase>(BossStartupTasks.TASK_DATABASE)
                openedDatabase = opened
                employees = EmployeeManager(
                    this@BossService,
                    opened.employeeStore(trades),
                    scope,
                )
                val created = EmployeeTree(
                    employees,
                    opened,
                    scope,
                    trades,
                    fgsController,
                )
                created.recover()
                tree.complete(created)
                Log.i(TAG, "Kotlin boss 就绪")
                created.startPersistent()
            } catch (cancel: CancellationException) {
                tree.completeExceptionally(cancel)
                throw cancel
            } catch (error: Throwable) {
                tree.completeExceptionally(error)
                Log.e(TAG, "boss 启动失败", error)
                try {
                    withContext(NonCancellable) { closeManagers(awaitStartup = false) }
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
            Log.w(TAG, "Failed to introspect BossService foregroundServiceType", error)
        }.getOrDefault(0)
        val baseMask = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
        } else {
            FGS_TYPE_SPECIAL_USE_BIT
        }
        return declared and baseMask.inv()
    }

    private fun buildNotification(): Notification {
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
        return Notification.Builder(this, CHANNEL)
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
    }

    private fun applyForegroundTypeMask(leasedMask: Int): Boolean {
        val notification = buildNotification()
        return try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startForeground(
                    ID,
                    notification,
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE or leasedMask,
                )
            } else if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && leasedMask != 0) {
                startForeground(ID, notification, leasedMask)
            } else {
                startForeground(ID, notification)
            }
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
        BossBinder.asBinder(
            object : Boss {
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
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeManagers(awaitStartup = true) }
        }
        super.onDestroy()
    }

    private suspend fun closeManagers(awaitStartup: Boolean) {
        if (awaitStartup) {
            runCatching {
                withTimeout(SHUTDOWN_TIMEOUT) { startJob?.cancelAndJoin() }
            }.onFailure { error -> Log.e(TAG, "Waiting for boss startup failed", error) }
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
                        if (::employees.isInitialized) employees.close()
                    }
                } else {
                    if (::employees.isInitialized) employees.close()
                    openedDatabase?.close()
                }
            }
        }.onFailure { error -> Log.e(TAG, "Boss shutdown failed", error) }
        startupEngine.invalidate(BossStartupTasks.TASK_DATABASE)
    }

    companion object {
        private val SHUTDOWN_TIMEOUT = 30.seconds
        private const val TAG = "BossService"
        private const val ID = 0x7201
        private const val CHANNEL = "asl.session"
        private const val FGS_TYPE_SPECIAL_USE_BIT = 1 shl 30
    }
}
