package com.github.rosetta.devtools

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.SupervisorService
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** Shared, self-healing binding from [DevToolsProvider] to [SupervisorService]'s [ISupervisor]. */
internal class SupervisorConnector(
    private val context: Context,
    private val scope: CoroutineScope,
    private val probeTimeout: Duration = PROBE_TIMEOUT,
    private val startTimeout: Duration = START_TIMEOUT,
) {
    // Accessed only on Dispatchers.Main.immediate, including all ServiceConnection callbacks.
    private var binding: Binding? = null
    private var awaitingStart = false

    /**
     * Returns a live [ISupervisor], or null when [SupervisorService] is not yet bound within the
     * bounded wait window (signaling the host CLI to start the FGS and retry).
     */
    suspend fun connect(): ISupervisor? {
        while (true) {
            val state = withContext(Dispatchers.Main.immediate) { acquireState() }
            if (state.endpoint != null) return state.endpoint
            val waiting = state.waiting ?: return null
            val connected = try {
                withTimeoutOrNull(state.timeout) { waiting.await() }
            } catch (_: RetryBinding) {
                withContext(Dispatchers.Main.immediate) { awaitingStart = true }
                return null
            }
            if (connected == null) {
                val replaceStale = withContext(Dispatchers.Main.immediate) {
                    if (binding === state.binding && state.binding.disconnected) {
                        state.binding.close(RetryBinding("Supervisor 断连后未重交付，重建绑定"))
                        true
                    } else {
                        if (binding === state.binding && awaitingStart) {
                            state.binding.close(RetryBinding("Supervisor 等待启动超时，重建绑定"))
                        }
                        awaitingStart = true
                        false
                    }
                }
                if (replaceStale) continue
                return null
            }
            val accepted = withContext(Dispatchers.Main.immediate) {
                val live = state.binding.endpoint()
                state.binding.failure?.let {
                    if (it is RetryBinding) {
                        awaitingStart = true
                        return@withContext false
                    }
                    throw it
                }
                if (binding === state.binding && live === connected) {
                    awaitingStart = false
                    true
                } else {
                    null
                }
            }
            when (accepted) {
                true -> return connected
                false -> return null
                null -> continue
            }
        }
    }

    fun close() {
        runBlocking(Dispatchers.Main.immediate) {
            binding?.close(CancellationException("Provider 已关闭"))
        }
    }

    private fun acquireState(): State {
        val current = binding ?: Binding().also {
            binding = it
            it.open()
        }
        current.failure?.let { error ->
            if (error is RetryBinding) {
                awaitingStart = true
                return State(current, null, null, probeTimeout)
            }
            throw error
        }
        val endpoint = current.endpoint()
        current.failure?.let { error ->
            if (error is RetryBinding) {
                awaitingStart = true
                return State(current, null, null, probeTimeout)
            }
            throw error
        }
        if (endpoint != null) {
            awaitingStart = false
            return State(current, endpoint, null, probeTimeout)
        }
        val timeout = if (awaitingStart) startTimeout else probeTimeout
        return State(current, null, current.connected, timeout)
    }

    private class State(
        val binding: Binding,
        val endpoint: ISupervisor?,
        val waiting: CompletableDeferred<ISupervisor>?,
        val timeout: Duration,
    )

    private inner class Binding : ServiceConnection {
        var connected = CompletableDeferred<ISupervisor>(scope.coroutineContext.job)
            private set
        private var value: ISupervisor? = null
        private var registered = false
        var disconnected = false
            private set
        var failure: Exception? = null
            private set

        fun open() {
            registered = true
            try {
                if (!context.bindService(
                        Intent(context, SupervisorService::class.java),
                        this,
                        0,
                    )
                ) {
                    close(RetryBinding("Supervisor 绑定请求被拒绝"))
                }
            } catch (error: SecurityException) {
                close(error)
            }
        }

        fun endpoint(): ISupervisor? {
            val current = value ?: return null
            if (current.asBinder().isBinderAlive) return current
            close(RetryBinding("Supervisor Binder 已失效"))
            return null
        }

        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            if (binding !== this) return
            disconnected = false
            value = ISupervisor.Stub.asInterface(binder)
            connected.complete(requireNotNull(value))
        }

        override fun onServiceDisconnected(name: ComponentName) {
            if (binding !== this) return
            disconnected = true
            value = null
            if (connected.isCompleted) connected = CompletableDeferred(scope.coroutineContext.job)
        }

        override fun onBindingDied(name: ComponentName) {
            if (binding === this) close(RetryBinding("Supervisor 绑定已失效"))
        }

        override fun onNullBinding(name: ComponentName) {
            if (binding === this) close(IllegalStateException("Supervisor 未提供管理接口"))
        }

        fun close(error: Exception) {
            failure = error
            value = null
            connected.completeExceptionally(error)
            if (binding === this) binding = null
            if (registered) {
                registered = false
                try {
                    context.unbindService(this)
                } catch (_: IllegalArgumentException) {
                    // A rejected SDK bind may already have removed its registration.
                }
            }
        }
    }

    private class RetryBinding(message: String) : Exception(message)

    private companion object {
        val PROBE_TIMEOUT = 250.milliseconds
        val START_TIMEOUT = 5.seconds
    }
}
