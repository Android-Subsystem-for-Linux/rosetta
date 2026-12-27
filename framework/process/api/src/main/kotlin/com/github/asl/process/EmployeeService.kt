package com.github.asl.process

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.Binder
import android.os.IBinder
import android.os.Parcelable
import android.os.Process
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import com.github.asl.parcel.process.EmployeeConnection
import com.github.asl.parcel.process.EmployeeDescription
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRef
import dagger.hilt.EntryPoints
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeout

/**
 * Base [LifecycleService] directly inherited by every Employee service domain. Instantiated via
 * `SplitComponentFactory` on virtual manifest slot components (`EmployeeSlot0..N`) using a
 * standard zero-arg Android `Service` constructor; [onCreate] injects process-scoped [EmployeeBirth]
 * and [EmployeeFactoryRegistry] from Hilt's `SingletonComponent`. Subclasses needing additional
 * Hilt bindings may opt into `@AndroidEntryPoint` independently.
 */
abstract class EmployeeService<Arguments : Parcelable> : LifecycleService() {
    private lateinit var birth: EmployeeBirth

    protected lateinit var factories: EmployeeFactoryRegistry
        private set

    @Suppress("UNCHECKED_CAST")
    protected val arguments: Arguments
        get() = birth.launch.arguments as Arguments

    protected val scope: CoroutineScope by lazy {
        CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO)
    }

    private val ending = AtomicBoolean(false)
    private val started = AtomicBoolean(false)
    private val hostBridge = EmployeeHostBridge()
    private val idleLock = Any()
    private val startLock = Any()
    private var idleTimerJob: Job? = null
    private var startResult: Deferred<IBinder>? = null
    private val idleTimeout: Duration?
        get() = (birth.launchPolicy as? EmployeeLaunchPolicy.SharedSingleton<*>)?.idleTimeout

    @Volatile
    private var selfHold: AutoCloseable? = null

    /** Whether this Employee retains its own Service binding so it can outlive a Supervisor restart. */
    protected open val retainSelf: Boolean get() = false

    /**
     * Whether [onCreate] calls `prctl(PR_SET_DUMPABLE, 1)` so runtimes that read `/proc/self/auxv`
     * (such as Go `c-shared` libraries or gVisor) work on non-debuggable, non-profileable builds.
     */
    protected open val enableDumpable: Boolean get() = false

    /**
     * Whether this Employee currently has no active client sessions and is eligible for automatic
     * idle reclamation or pressure `trim()` under [EmployeeLaunchPolicy.SharedSingleton].
     */
    protected open val isIdle: Boolean get() = false

    /**
     * Exposes the business endpoint [IBinder] returned to callers of `Supervisor.spawn` /
     * `EmployeeHost.ensureSingleton`. Pure Unix-socket services inherit the default token [Binder].
     */
    protected open fun createEndpointBinder(): IBinder = Binder()

    /** Invoked once during [EmployeeControl.connect] after [createEndpointBinder] and [retainSelf]. */
    protected open suspend fun onStartEmployee() {}

    /** Supervisor's object for this Employee, delivered after creation and after each Supervisor restart. */
    protected open suspend fun onHostAttached(host: EmployeeHost) {}

    /** The child Employees this Employee binds itself, for adoption by a restarted Supervisor. */
    protected open suspend fun collectChildren(): List<EmployeeRef> = emptyList()

    /** Releases children or cached memory when Employee slots run low. */
    protected open suspend fun onTrim() {}

    /** Releases all resources synchronously before the process terminates via `Process.killProcess`. */
    protected abstract suspend fun onClose()

    /**
     * Leases Android [android.content.pm.ServiceInfo] `FOREGROUND_SERVICE_TYPE_*` flags from
     * `SupervisorService`. Safe to call early during [onStartEmployee] (awaits initial host
     * attachment). Active leases are replayed automatically if Supervisor restarts; [onRevoked]
     * runs if replay is denied by the system.
     */
    protected suspend fun acquireForegroundService(
        typeMask: Int,
        onRevoked: (() -> Unit)? = null,
    ): ForegroundLease? = hostBridge.acquireForegroundService(typeMask, onRevoked)

    /** Notifies [EmployeeService] that [isIdle] may have transitioned. */
    protected fun notifyIdleStateChanged() = refreshIdleTimer()

    protected fun terminate() {
        if (!ending.compareAndSet(false, true)) return
        synchronized(idleLock) {
            idleTimerJob?.cancel()
            idleTimerJob = null
        }
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeEmployee() }
        }
    }

    override fun onCreate() {
        if (enableDumpable) {
            // Zygote leaves apps that are neither debuggable nor profileable non-dumpable, and
            // then /proc/self/auxv is unreadable. Runtimes such as Go c-shared libraries and gVisor
            // rely on it for vDSO and HWCAP discovery.
            Os.prctl(OsConstants.PR_SET_DUMPABLE, 1, 0, 0, 0)
        }
        super.onCreate()
        val entryPoint = EntryPoints.get(applicationContext, EmployeeServiceEntryPoint::class.java)
        birth = entryPoint.employeeBirth()
        factories = entryPoint.employeeFactories()
    }

    override fun onBind(intent: Intent): IBinder? {
        super.onBind(intent)
        val requestedId = EmployeeSlots.employeeIdFrom(intent) ?: return null
        if (requestedId != birth.launch.id) return null
        return management
    }

    private fun refreshIdleTimer() {
        val timeout = idleTimeout ?: return
        synchronized(idleLock) {
            if (ending.get() || !isIdle) {
                idleTimerJob?.cancel()
                idleTimerJob = null
                return
            }
            if (idleTimerJob?.isActive == true) return
            val launched = scope.launch(start = CoroutineStart.LAZY) {
                delay(timeout)
                val self = coroutineContext[Job]
                val shouldTerminate = synchronized(idleLock) {
                    if (self == null || idleTimerJob !== self) {
                        false
                    } else {
                        idleTimerJob = null
                        !ending.get() && isIdle
                    }
                }
                if (shouldTerminate) {
                    Log.i(
                        TAG,
                        "Idle singleton ${birth.launch.type.value} timed out after $timeout",
                    )
                    terminate()
                }
            }
            idleTimerJob = launched
            launched.start()
        }
    }

    private fun retainSelfBinding(): AutoCloseable {
        val connection = object : ServiceConnection, AutoCloseable {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                // This binding keeps AMS importance; business calls use the endpoint Binder.
            }

            override fun onServiceDisconnected(name: ComponentName) {
                // A terminating process has no local endpoint to recover.
            }

            override fun close() {
                unbindService(this)
            }
        }
        val intent = EmployeeSlots.bindIntent(this, birth.slotComponent, birth.launch.id)
        check(bindService(intent, connection, Context.BIND_AUTO_CREATE)) {
            "Employee self-binding rejected for ${birth.slotComponent}"
        }
        return connection
    }

    private val management: IBinder by lazy {
        EmployeeControlBinder.asBinder(
            object : EmployeeControl {
                override suspend fun connect(): EmployeeConnection {
                    val endpointBinder = awaitStarted()
                    return EmployeeConnection(
                        EmployeeDescription(
                            birth.launch,
                            instanceToken,
                            Process.myPid(),
                            Process.myUid(),
                        ),
                        endpointBinder,
                    )
                }

                override suspend fun attachHost(host: EmployeeHost) {
                    // Publish the host before awaitStarted() so acquireForegroundService() inside
                    // onStartEmployee() never deadlocks waiting for connect() to return.
                    if (!ending.get()) hostBridge.onHostAttached(host)
                    awaitStarted()
                    onHostAttached(host)
                }

                override suspend fun children(): List<EmployeeRef> {
                    awaitStarted()
                    return collectChildren()
                }

                override suspend fun trim() {
                    awaitStarted()
                    onTrim()
                    if (birth.launchPolicy is EmployeeLaunchPolicy.SharedSingleton<*> && isIdle) {
                        terminate()
                    }
                }

                override fun stop(expectedId: EmployeeId) {
                    if (birth.launch.id != expectedId) return
                    terminate()
                }
            },
            scope,
        )
    }

    private suspend fun awaitStarted(): IBinder {
        val deferred = synchronized(startLock) {
            check(!ending.get()) { "Employee is stopping" }
            startResult ?: scope.async(start = CoroutineStart.LAZY) {
                check(!ending.get()) { "Employee is stopping" }
                started.set(true)
                val endpointBinder = createEndpointBinder()
                check(!ending.get()) { "Employee is stopping" }
                if (retainSelf) {
                    selfHold = retainSelfBinding()
                }
                onStartEmployee()
                check(!ending.get()) { "Employee is stopping" }
                refreshIdleTimer()
                endpointBinder
            }.also { startResult = it }
        }
        val endpoint = deferred.await()
        check(!ending.get()) { "Employee is stopping" }
        return endpoint
    }

    private suspend fun closeEmployee() {
        try {
            runCatching {
                withTimeout(SHUTDOWN_TIMEOUT) {
                    val pending = synchronized(startLock) { startResult }
                    pending?.cancelAndJoin()
                    try {
                        if (started.get()) {
                            onClose()
                        }
                    } finally {
                        withContext(NonCancellable) { hostBridge.releaseAll() }
                        selfHold?.close()
                        selfHold = null
                    }
                }
            }.onFailure { error -> Log.e(TAG, "Employee shutdown failed", error) }
        } finally {
            stopSelf()
            Process.killProcess(Process.myPid())
        }
    }

    override fun onDestroy() {
        terminate()
        super.onDestroy()
    }

    private companion object {
        val SHUTDOWN_TIMEOUT = 30.seconds
        const val TAG = "AslEmployee"
        val instanceToken: String = UUID.randomUUID().toString()
    }
}
