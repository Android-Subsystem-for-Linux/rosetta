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

    internal class IdleTimerController(
        private val scope: CoroutineScope,
        private val isEnding: () -> Boolean,
        private val onTimeout: (Duration) -> Unit,
    ) {
        private val lock = Any()
        private var timerJob: Job? = null
        private var timeout: Duration? = null

        fun configure(duration: Duration?) {
            synchronized(lock) {
                timeout = duration
            }
        }

        fun refresh(isIdle: () -> Boolean) {
            synchronized(lock) {
                val configured = timeout ?: return
                if (isEnding() || !isIdle()) {
                    timerJob?.cancel()
                    timerJob = null
                    return
                }
                if (timerJob?.isActive == true) return
                val launched = scope.launch(start = CoroutineStart.LAZY) {
                    delay(configured)
                    val self = coroutineContext[Job]
                    val shouldTerminate = synchronized(lock) {
                        if (self == null || timerJob !== self || !self.isActive) {
                            false
                        } else {
                            timerJob = null
                            !isEnding() && isIdle()
                        }
                    }
                    if (shouldTerminate) {
                        onTimeout(configured)
                    }
                }
                timerJob = launched
                launched.start()
            }
        }

        fun cancel() {
            synchronized(lock) {
                timerJob?.cancel()
                timerJob = null
            }
        }
    }

    internal class TradeLifecycle(
        private val scope: CoroutineScope,
        private val hostBridge: EmployeeHostBridge,
        private val isEnding: () -> Boolean,
        private val instantiate: suspend () -> BoundTrade,
        private val onBound: () -> Unit,
    ) {
        private val instantiatedResult: Deferred<BoundTrade> =
            scope.async(start = CoroutineStart.LAZY) {
                val created = instantiate()
                check(!isEnding()) { "Employee is stopping" }
                created
            }
        private val boundResult: Deferred<BoundTrade> =
            scope.async(start = CoroutineStart.LAZY) {
                val created = instantiatedResult.await()
                check(!isEnding()) { "Employee is stopping" }
                created.trade.bound()
                check(!isEnding()) { "Employee is stopping" }
                onBound()
                created
            }

        suspend fun connect(): BoundTrade {
            val created = instantiatedTrade()
            // Start Trade.bound() without blocking connect() so a trade calling
            // acquireForegroundService() inside bound() can receive attachHost() without deadlock.
            boundResult.start()
            return created
        }

        suspend fun attachHost(host: EmployeeHost) {
            instantiatedTrade()
            hostBridge.onHostAttached(host)
            val active = activeTrade()
            active.trade.attachHost(host)
        }

        suspend fun activeTrade(): BoundTrade {
            val selected = boundResult.await()
            check(!isEnding()) { "Employee is stopping" }
            return selected
        }

        suspend fun cancelAndJoin() {
            boundResult.cancelAndJoin()
            instantiatedResult.cancelAndJoin()
        }

        private suspend fun instantiatedTrade(): BoundTrade {
            val created = instantiatedResult.await()
            check(!isEnding()) { "Employee is stopping" }
            return created
        }
    }

    internal data class BoundTrade(
        val trade: Trade<*, *>,
        val endpointBinder: IBinder,
        val launchPolicy: TradeLaunchPolicy<*>,
    )

    private val ending = AtomicBoolean(false)
    private val hostBridge = EmployeeHostBridge()
    private val idleTimer by lazy {
        IdleTimerController(scope, ending::get) { timeout ->
            if (Log.isLoggable(TAG, Log.INFO)) {
                Log.i(TAG, "Idle singleton ${launch.trade.value} timed out after $timeout")
            }
            terminate()
        }
    }
    private lateinit var launch: EmployeeLaunch
    private lateinit var tradeLifecycle: TradeLifecycle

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
        tradeLifecycle = TradeLifecycle(
            scope = scope,
            hostBridge = hostBridge,
            isEnding = ending::get,
            instantiate = {
                val trades = entryPoint.tradeFactoryRegistry()
                val factory = trades.get(requested.trade)
                val policy = factory.launchPolicy
                idleTimer.configure((policy as? TradeLaunchPolicy.SharedSingleton<*>)?.idleTimeout)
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
                BoundTrade(selected, endpointBinder, policy)
            },
            onBound = ::refreshIdleTimer,
        )
    }

    private fun refreshIdleTimer() {
        val currentTrade = trade ?: return
        idleTimer.refresh { currentTrade.isIdle }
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
                    val created = tradeLifecycle.connect()
                    return EmployeeConnection(
                        EmployeeDescription(
                            launch,
                            instanceToken,
                            Process.myPid(),
                            Process.myUid(),
                        ),
                        created.endpointBinder,
                    )
                }

                override suspend fun attachHost(host: EmployeeHost) {
                    tradeLifecycle.attachHost(host)
                }

                override suspend fun children(): List<EmployeeRef> =
                    tradeLifecycle.activeTrade().trade.children()

                override suspend fun trim() {
                    val active = tradeLifecycle.activeTrade()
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

    private fun terminate() {
        if (!ending.compareAndSet(false, true)) return
        idleTimer.cancel()
        lifecycleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            withContext(NonCancellable + Dispatchers.IO) { closeTrade() }
        }
    }

    private suspend fun closeTrade() {
        try {
            runCatching {
                withTimeout(SHUTDOWN_TIMEOUT) {
                    if (::tradeLifecycle.isInitialized) tradeLifecycle.cancelAndJoin()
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
