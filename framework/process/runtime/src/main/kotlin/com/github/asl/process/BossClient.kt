package com.github.asl.process

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.foundation.os.ProcessContext
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first

/**
 * Shared process-wide client binding to [BossService]. Holds one
 * `BIND_AUTO_CREATE | BIND_IMPORTANT | BIND_INCLUDE_CAPABILITIES` connection while any [Lease] is
 * active.
 */
object BossClient {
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
    class Lease internal constructor() : AutoCloseable {
        private val closed = AtomicBoolean(false)

        val state: StateFlow<State> get() = BossClient.state

        fun retry(startForeground: Boolean = false) {
            if (closed.get()) return
            if (startForeground) {
                val app = ProcessContext.application
                app.startForegroundService(bossIntent(app))
            }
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

    private const val TAG = "BossClient"
    private const val BIND_FLAGS =
        Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT or Context.BIND_INCLUDE_CAPABILITIES

    private val lock = Any()
    private val _state = MutableStateFlow<State>(State.Disconnected)
    private var activeConnection: ServiceConnection? = null
    private var refCount = 0

    val state: StateFlow<State> = _state.asStateFlow()

    fun acquire(startForeground: Boolean = false): Lease {
        if (startForeground) {
            val app = ProcessContext.application
            app.startForegroundService(bossIntent(app))
        }
        val lease = Lease()
        synchronized(lock) {
            refCount++
            ensureBoundLocked()
        }
        return lease
    }

    private fun bossIntent(app: Context): Intent = Intent(app, BossService::class.java)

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
        val app = ProcessContext.application
        // While the UI is in front, AMS gives a BIND_IMPORTANT service the client's top-app
        // scheduling group, and the Boss's own BIND_IMPORTANT passes it on to the employees.
        // In the foreground group the scheduler keeps their bursty threads on the little cores.
        if (!app.bindService(bossIntent(app), connection, BIND_FLAGS)) {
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
        runCatching { ProcessContext.application.unbindService(connection) }.onFailure {}
    }
}
