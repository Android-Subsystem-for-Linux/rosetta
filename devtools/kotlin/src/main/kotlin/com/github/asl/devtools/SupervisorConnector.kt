package com.github.asl.devtools

import android.content.ComponentName
import android.content.Context
import android.content.ServiceConnection
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import com.github.asl.binder.BinderRpc
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.process.Supervisor
import com.github.asl.process.SupervisorBinder
import com.github.asl.process.SupervisorClient
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/** Shared, self-healing binding from [DevToolsProvider] to `SupervisorService`'s [Supervisor]. */
class SupervisorConnector(
    private val scope: CoroutineScope,
    private val context: Context = ProcessContext.application,
    private val probeTimeout: Duration = PROBE_TIMEOUT,
    private val rebindTimeout: Duration = REBIND_TIMEOUT,
) {
    private val closed = AtomicBoolean(false)

    // Accessed only on Dispatchers.Main.immediate, including all ServiceConnection callbacks.
    private var binding: Binding? = null

    suspend fun connect(requestStart: suspend () -> Unit): Supervisor {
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
                            state.binding.close(
                                RetryBinding("Supervisor 启动后未交付连接，重建绑定"),
                            )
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
        if (!closed.compareAndSet(false, true)) return
        if (Looper.myLooper() == Looper.getMainLooper()) {
            binding?.close(CancellationException("Provider 已关闭"))
        } else {
            Handler(Looper.getMainLooper()).post {
                binding?.close(CancellationException("Provider 已关闭"))
            }
        }
    }

    private fun acquireState(): State {
        if (closed.get()) throw CancellationException("Provider 已关闭")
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

    private suspend fun accept(target: Binding, candidate: Supervisor): Boolean =
        withContext(Dispatchers.Main.immediate) {
            if (closed.get()) throw CancellationException("Provider 已关闭")
            target.failure?.let { error ->
                if (error is RetryBinding) return@withContext false
                throw error
            }
            binding === target && target.endpoint() === candidate
        }

    private class State(
        val binding: Binding,
        val endpoint: Supervisor?,
        val waiting: CompletableDeferred<Supervisor>?,
    )

    private inner class Binding : ServiceConnection {
        var connected = CompletableDeferred<Supervisor>(scope.coroutineContext.job)
            private set
        private var value: Supervisor? = null
        private var registered = false
        var failure: Exception? = null
            private set

        fun open() {
            registered = true
            try {
                if (!context.bindService(
                        SupervisorClient.serviceIntent(context),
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

        fun endpoint(): Supervisor? {
            val current = value ?: return null
            if (BinderRpc.binderOf(current).isBinderAlive) return current
            close(RetryBinding("Supervisor Binder 已失效"))
            return null
        }

        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            if (binding !== this) return
            if (closed.get()) {
                close(CancellationException("Provider 已关闭"))
                return
            }
            value = SupervisorBinder.asClient(binder)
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
