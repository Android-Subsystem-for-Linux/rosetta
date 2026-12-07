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
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** Shared, self-healing binding from [DevToolsProvider] to [SupervisorService]'s [ISupervisor]. */
class SupervisorConnector(
    private val context: Context,
    private val scope: CoroutineScope,
    private val probeTimeout: Duration = PROBE_TIMEOUT,
    private val rebindTimeout: Duration = REBIND_TIMEOUT,
) {
    // Accessed only on Dispatchers.Main.immediate, including all ServiceConnection callbacks.
    private var binding: Binding? = null

    suspend fun connect(requestStart: suspend () -> Unit): ISupervisor {
        while (true) {
            val state = withContext(Dispatchers.Main.immediate) { acquireState() }
            if (state.endpoint != null) return state.endpoint
            val waiting = state.waiting
            if (waiting == null) {
                delay(RETRY_DELAY)
                continue
            }
            try {
                // Fast probe: if SupervisorService is already running in :supervisor,
                // onServiceConnected arrives in milliseconds and skips an unnecessary adb start.
                val warm = withTimeoutOrNull(probeTimeout) { waiting.await() }
                if (warm != null) {
                    if (accept(state.binding, warm)) return warm
                    continue
                }
                requestStart()
                val connected = withTimeoutOrNull(rebindTimeout) { waiting.await() }
                if (connected == null) {
                    withContext(Dispatchers.Main.immediate) {
                        if (binding === state.binding) {
                            state.binding.close(RetryBinding("Supervisor 启动后未交付连接，重建绑定"))
                        }
                    }
                    continue
                }
                if (accept(state.binding, connected)) return connected
            } catch (_: RetryBinding) {
                // A false/dead binding is no longer registered. Retry within the session deadline.
                delay(RETRY_DELAY)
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
            if (error is RetryBinding) return State(current, null, null)
            throw error
        }
        val endpoint = current.endpoint()
        current.failure?.let { error ->
            if (error is RetryBinding) return State(current, null, null)
            throw error
        }
        return if (endpoint != null) {
            State(current, endpoint, null)
        } else {
            State(current, null, current.connected)
        }
    }

    private suspend fun accept(target: Binding, candidate: ISupervisor): Boolean =
        withContext(Dispatchers.Main.immediate) {
            target.failure?.let { error ->
                if (error is RetryBinding) return@withContext false
                throw error
            }
            binding === target && target.endpoint() === candidate
        }

    private class State(
        val binding: Binding,
        val endpoint: ISupervisor?,
        val waiting: CompletableDeferred<ISupervisor>?,
    )

    private inner class Binding : ServiceConnection {
        var connected = CompletableDeferred<ISupervisor>(scope.coroutineContext.job)
            private set
        private var value: ISupervisor? = null
        private var registered = false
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
            value = ISupervisor.Stub.asInterface(binder)
            connected.complete(requireNotNull(value))
        }

        override fun onServiceDisconnected(name: ComponentName) {
            if (binding !== this) return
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
        val PROBE_TIMEOUT = 100.milliseconds
        val REBIND_TIMEOUT = 5.seconds
        val RETRY_DELAY = 250.milliseconds
    }
}
