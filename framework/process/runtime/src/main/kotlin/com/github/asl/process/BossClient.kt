package com.github.asl.process

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.BinderServiceDescriptor
import dagger.hilt.EntryPoint
import dagger.hilt.InstallIn
import dagger.hilt.android.EntryPointAccessors
import dagger.hilt.android.qualifiers.ApplicationContext
import dagger.hilt.components.SingletonComponent
import java.util.concurrent.atomic.AtomicBoolean
import javax.inject.Inject
import javax.inject.Singleton
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Shared client binding to [BossService]. Holds one
 * `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` connection while any [Lease] is
 * active.
 */
@Singleton
class BossClient @Inject constructor(@ApplicationContext context: Context) {
    @EntryPoint
    @InstallIn(SingletonComponent::class)
    interface Provider {
        fun bossClient(): BossClient
    }

    enum class Failure(val message: String) {
        BIND_FAILED("Failed to bind BossService"),
        BINDING_DIED("Boss binding died"),
        NULL_BINDING("Boss returned null binding"),
    }

    sealed interface State {
        data object Disconnected : State

        data object Connecting : State

        data object Reconnecting : State

        data class Connected(val boss: Boss) : State

        data class Failed(val failure: Failure) : State
    }

    /** Ref-counted binding lease; closing the last active lease unbinds [BossService]. */
    inner class Lease internal constructor() : AutoCloseable {
        private val closed = AtomicBoolean(false)

        val state: StateFlow<State> get() = this@BossClient.state

        fun retry(startForeground: Boolean = false) {
            if (closed.get()) return
            if (startForeground) appContext.startForegroundService(bossIntent)
            synchronized(lock) { if (!closed.get() && refCount > 0) ensureBoundLocked() }
        }

        suspend fun awaitBoss(): Boss =
            when (val s = state.first { it is State.Connected || it is State.Failed }) {
                is State.Connected -> s.boss

                is State.Failed -> throw IllegalStateException(s.failure.message)

                State.Disconnected, State.Connecting, State.Reconnecting ->
                    error("Unexpected terminal state: $s")
            }

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            synchronized(lock) {
                refCount = (refCount - 1).coerceAtLeast(0)
                if (refCount == 0) {
                    unbindLocked()
                    _state.value = State.Disconnected
                }
            }
        }
    }

    private val appContext = context.applicationContext
    private val bossIntent = Intent(appContext, BossService::class.java)
    private val lock = Any()
    private val _state = MutableStateFlow<State>(State.Disconnected)
    private var activeConnection: ServiceConnection? = null
    private var refCount = 0

    val state: StateFlow<State> = _state.asStateFlow()

    fun acquire(startForeground: Boolean = false): Lease {
        if (startForeground) appContext.startForegroundService(bossIntent)
        val lease = Lease()
        synchronized(lock) {
            refCount++
            ensureBoundLocked()
        }
        return lease
    }

    /**
     * Publishes [impl] under [name] in [BossService]'s endpoint registry for the lifetime of the
     * returned handle (or [scope]), re-registering automatically across `:boss` restarts without
     * starting the foreground service.
     */
    // Cross-process boundary: `:boss` crashes surface as runtime errors and recover on reconnect.
    @Suppress("TooGenericExceptionCaught")
    fun <T : Any> publishEndpoint(
        scope: CoroutineScope,
        service: BinderServiceDescriptor<T>,
        impl: T,
        name: String = service.descriptor,
    ): AutoCloseable {
        if (!scope.isActive) return AutoCloseable {}
        val binder = service.asBinder(impl, scope)
        val job = scope.launch(Dispatchers.IO, start = CoroutineStart.UNDISPATCHED) {
            val lease = acquire(startForeground = false)
            lease.use { lease ->
                lease.state.collectLatest { current ->
                    when (current) {
                        is State.Connected -> {
                            try {
                                current.boss.registerEndpoint(name, binder)
                                awaitCancellation()
                            } catch (cancel: CancellationException) {
                                throw cancel
                            } catch (error: Exception) {
                                Log.w(TAG, "注册进程端点 $name 失败", error)
                            } finally {
                                if (BinderRpc.binderOf(current.boss).isBinderAlive) {
                                    withContext(NonCancellable) {
                                        runCatching {
                                            current.boss.unregisterEndpoint(name, binder)
                                        }.onFailure { error ->
                                            Log.w(TAG, "注销进程端点 $name 失败", error)
                                        }
                                    }
                                }
                            }
                        }

                        is State.Failed -> {
                            if (current.failure == Failure.BINDING_DIED) {
                                delay(ENDPOINT_RETRY_DELAY)
                                lease.retry(startForeground = false)
                            }
                        }

                        State.Disconnected,
                        State.Connecting,
                        State.Reconnecting,
                        -> Unit
                    }
                }
            }
        }
        return AutoCloseable { job.cancel() }
    }

    private fun ensureBoundLocked() {
        val current = _state.value
        if (current is State.Connected && BinderRpc.binderOf(current.boss).isBinderAlive) return
        if (activeConnection != null &&
            (current is State.Connecting || current is State.Reconnecting)
        ) {
            return
        }
        unbindLocked()
        val connection = createConnection()
        activeConnection = connection
        _state.value = State.Connecting
        // While the UI is in front, AMS gives a BIND_IMPORTANT service the client's top-app
        // scheduling group, and the Boss's own BIND_IMPORTANT passes it on to the employees.
        // In the foreground group the scheduler keeps their bursty threads on the little cores.
        if (!appContext.bindService(bossIntent, connection, BIND_FLAGS)) {
            activeConnection = null
            _state.value = State.Failed(Failure.BIND_FAILED)
        }
    }

    private fun createConnection(): ServiceConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            synchronized(lock) {
                if (activeConnection === this) {
                    _state.value = State.Connected(BossBinder.asClient(service))
                }
            }
        }

        override fun onServiceDisconnected(name: ComponentName) {
            synchronized(lock) { if (activeConnection === this) _state.value = State.Reconnecting }
        }

        override fun onBindingDied(name: ComponentName) = failConnection(this, Failure.BINDING_DIED)

        override fun onNullBinding(name: ComponentName) = failConnection(this, Failure.NULL_BINDING)
    }

    private fun failConnection(connection: ServiceConnection, failure: Failure) {
        Log.w(TAG, failure.message)
        synchronized(lock) {
            if (activeConnection !== connection) return
            unbindLocked()
            _state.value = State.Failed(failure)
        }
    }

    private fun unbindLocked() {
        val connection = activeConnection ?: return
        activeConnection = null
        runCatching { appContext.unbindService(connection) }.onFailure {}
    }

    companion object {
        private const val TAG = "BossClient"
        private val ENDPOINT_RETRY_DELAY = 250.milliseconds
        private const val BIND_FLAGS =
            Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT or Context.BIND_INCLUDE_CAPABILITIES

        fun from(context: Context): BossClient = EntryPointAccessors.fromApplication(
            context.applicationContext,
            Provider::class.java,
        ).bossClient()
    }
}
