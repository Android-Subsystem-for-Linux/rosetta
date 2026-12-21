package com.github.asl.process

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.Process
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.core.content.IntentCompat
import androidx.lifecycle.LifecycleService
import androidx.lifecycle.lifecycleScope
import com.github.asl.parcel.process.EmployeeConnection
import com.github.asl.parcel.process.EmployeeDescription
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeRef
import com.github.asl.process.annotations.EmployeeProcess
import com.github.asl.process.di.EmployeeEntryPoint
import dagger.hilt.android.EntryPointAccessors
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

@EmployeeProcess(count = 512, name = "employee")
open class EmployeeService : LifecycleService() {
    // Base of 512 KSP-generated subclasses; use Hilt @EntryPoint instead of @AndroidEntryPoint.
    private val entryPoint by lazy {
        EntryPointAccessors.fromApplication(applicationContext, EmployeeEntryPoint::class.java)
    }
    private val scope by lazy {
        CoroutineScope(lifecycleScope.coroutineContext + Dispatchers.IO)
    }

    private data class BoundTrade(
        val trade: Trade<*, *>,
        val endpointBinder: IBinder,
        val launchPolicy: TradeLaunchPolicy<*>,
    )

    private val ending = AtomicBoolean(false)
    private val hostBridge = EmployeeHostBridge()
    private val idleLock = Any()
    private var idleTimerJob: Job? = null
    private var idleTimeout: Duration? = null
    private lateinit var launch: EmployeeLaunch
    private lateinit var tradeResult: Deferred<BoundTrade>

    @Volatile
    private var trade: Trade<*, *>? = null

    @Volatile
    private var selfHold: AutoCloseable? = null

    override fun onCreate() {
        // Zygote leaves apps that are neither debuggable nor profileable non-dumpable, and
        // then /proc/self/auxv is unreadable. Go loaded as a library finds its vDSO and CPU
        // features only there, and gVisor reads the HWCAP it passes to guests from it.
        Os.prctl(OsConstants.PR_SET_DUMPABLE, 1, 0, 0, 0)
        super.onCreate()
    }

    override fun onBind(intent: Intent): IBinder? {
        super.onBind(intent)
        val requested = IntentCompat.getParcelableExtra(
            intent,
            EmployeeManager.EXTRA_LAUNCH,
            EmployeeLaunch::class.java,
        ) ?: return null
        if (frozenLaunch != null && frozenLaunch != requested) return null
        if (!::launch.isInitialized) initialize(requested)
        return management
    }

    private fun initialize(requested: EmployeeLaunch) {
        launch = requested
        frozenLaunch = requested
        tradeResult = scope.async(start = CoroutineStart.LAZY) {
            val trades = entryPoint.tradeFactoryRegistry()
            val factory = trades.get(requested.trade)
            val policy = factory.launchPolicy
            synchronized(idleLock) {
                idleTimeout = (policy as? TradeLaunchPolicy.SharedSingleton<*>)?.idleTimeout
            }
            val environment = EmployeeEnvironment(
                context = this@EmployeeService,
                lifecycleOwner = this@EmployeeService,
                launch = requested,
                scope = scope,
                trades = trades,
                terminate = ::terminate,
                hostBridge = hostBridge,
                onIdleStateChanged = ::refreshIdleTimer,
            )
            val (selected, endpointBinder) = factory.instantiateBound(
                requested.arguments,
                environment,
            )
            trade = selected
            check(!ending.get()) { "Employee is stopping" }
            if (selected.retainSelf) {
                selfHold = retainSelf(requested)
            }
            selected.bound()
            check(!ending.get()) { "Employee is stopping" }
            refreshIdleTimer()
            BoundTrade(selected, endpointBinder, policy)
        }
    }

    private fun refreshIdleTimer() {
        val currentTrade = trade ?: return
        synchronized(idleLock) {
            val timeout = idleTimeout ?: return
            if (ending.get() || !currentTrade.isIdle) {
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
                        !ending.get() && currentTrade.isIdle
                    }
                }
                if (shouldTerminate) {
                    Log.i(TAG, "Idle singleton ${launch.trade.value} timed out after $timeout")
                    terminate()
                }
            }
            idleTimerJob = launched
            launched.start()
        }
    }

    private fun retainSelf(requested: EmployeeLaunch): AutoCloseable {
        val connection = object : ServiceConnection, AutoCloseable {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                // This binding keeps AMS importance; business calls use the trade's endpoint.
            }

            override fun onServiceDisconnected(name: ComponentName) {
                // A terminating process has no local endpoint to recover.
            }

            override fun close() {
                unbindService(this)
            }
        }
        val intent = Intent(this, javaClass).putExtra(EmployeeManager.EXTRA_LAUNCH, requested)
        check(bindService(intent, connection, Context.BIND_AUTO_CREATE)) {
            "Employee self-binding rejected"
        }
        return connection
    }

    private val management: IBinder by lazy {
        EmployeeControlBinder.asBinder(
            object : EmployeeControl {
                override suspend fun connect(): EmployeeConnection {
                    val active = activeTrade()
                    return EmployeeConnection(
                        EmployeeDescription(
                            launch,
                            instanceToken,
                            Process.myPid(),
                            Process.myUid(),
                        ),
                        active.endpointBinder,
                    )
                }

                override suspend fun attachHost(host: EmployeeHost) {
                    val active = activeTrade()
                    hostBridge.onHostAttached(host)
                    active.trade.attachHost(host)
                }

                override suspend fun children(): List<EmployeeRef> = activeTrade().trade.children()

                override suspend fun trim() {
                    val active = activeTrade()
                    active.trade.trim()
                    if (active.launchPolicy is TradeLaunchPolicy.SharedSingleton<*> &&
                        active.trade.isIdle
                    ) {
                        terminate()
                    }
                }

                override fun stop(expectedId: EmployeeId) {
                    if (!::launch.isInitialized || launch.id != expectedId) return
                    terminate()
                }
            },
            scope,
        )
    }

    private suspend fun activeTrade(): BoundTrade {
        val selected = tradeResult.await()
        check(!ending.get()) { "Employee is stopping" }
        return selected
    }

    private fun terminate() {
        if (!ending.compareAndSet(false, true)) return
        synchronized(idleLock) {
            idleTimerJob?.cancel()
            idleTimerJob = null
        }
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeTrade() }
        }
    }

    private suspend fun closeTrade() {
        try {
            runCatching {
                withTimeout(SHUTDOWN_TIMEOUT) {
                    if (::tradeResult.isInitialized) tradeResult.cancelAndJoin()
                    try {
                        trade?.close()
                    } finally {
                        withContext(NonCancellable) { hostBridge.releaseAll() }
                        selfHold?.close()
                        selfHold = null
                    }
                }
            }.onFailure { error -> Log.e(TAG, "Trade shutdown failed", error) }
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
        var frozenLaunch: EmployeeLaunch? = null
    }
}
