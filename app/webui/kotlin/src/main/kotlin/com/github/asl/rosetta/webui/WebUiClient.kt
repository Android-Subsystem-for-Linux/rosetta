package com.github.asl.rosetta.webui

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.util.Log
import com.github.asl.binder.BinderRpc
import com.github.asl.foundation.os.ProcessContext
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.first

/**
 * Process-level singleton connection from `:main` to the standalone `:webui` [WebUiService].
 * Bound with `BIND_AUTO_CREATE | BIND_IMPORTANT` and kept alive independently of Activity
 * lifecycles so configuration changes never bounce the Go backend.
 */
object WebUiClient {
    enum class Failure(val message: String) {
        BIND_FAILED("Failed to bind WebUiService"),
        BINDING_DIED("WebUiService binding died"),
        NULL_BINDING("WebUiService returned null binding"),
    }

    sealed interface State {
        data object Disconnected : State

        data object Connecting : State

        data object Reconnecting : State

        data class Connected(val control: WebUiControl) : State

        data class Failed(val failure: Failure) : State
    }

    private const val TAG = "WebUiClient"
    private const val WEBUI_SERVICE_CLASS = "com.github.asl.rosetta.webui.WebUiService"
    private const val BIND_FLAGS = Context.BIND_AUTO_CREATE or Context.BIND_IMPORTANT

    private val lock = Any()
    private val _state = MutableStateFlow<State>(State.Disconnected)
    private var activeConnection: ServiceConnection? = null

    val state: StateFlow<State> = _state.asStateFlow()

    fun serviceIntent(context: Context = ProcessContext.application): Intent =
        Intent().setClassName(context, WEBUI_SERVICE_CLASS)

    fun currentOrNull(): WebUiControl? = synchronized(lock) {
        val current = _state.value as? State.Connected ?: return@synchronized null
        current.control.takeIf { BinderRpc.binderOf(it).isBinderAlive }
    }

    fun isAlive(): Boolean = currentOrNull() != null

    suspend fun connect(): WebUiControl {
        synchronized(lock) { ensureBoundLocked() }
        return when (val s = state.first { it is State.Connected || it is State.Failed }) {
            is State.Connected -> s.control

            is State.Failed -> throw IllegalStateException(s.failure.message)

            State.Disconnected, State.Connecting, State.Reconnecting ->
                error("Unexpected terminal state: $s")
        }
    }

    /** Tears down any dead or stale binding and initiates a fresh bind to `:webui`. */
    fun reconnect() {
        synchronized(lock) {
            unbindLocked()
            _state.value = State.Disconnected
            ensureBoundLocked()
        }
    }

    private fun ensureBoundLocked() {
        val current = _state.value
        if (current is State.Connected && BinderRpc.binderOf(current.control).isBinderAlive) {
            return
        }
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
        if (!app.bindService(serviceIntent(app), connection, BIND_FLAGS)) {
            activeConnection = null
            _state.value = State.Failed(Failure.BIND_FAILED)
        }
    }

    private fun createConnection(): ServiceConnection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            synchronized(lock) {
                if (activeConnection === this) {
                    _state.value = State.Connected(WebUiControlBinder.asClient(service))
                }
            }
        }

        override fun onServiceDisconnected(name: ComponentName) {
            synchronized(lock) {
                if (activeConnection === this) {
                    _state.value = State.Reconnecting
                }
            }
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
