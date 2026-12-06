package com.github.rosetta.devtools

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import com.github.rosetta.worker.ISupervisor
import com.github.rosetta.worker.SupervisorService
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext

/** Shared, self-healing binding from [DevToolsProvider] to [SupervisorService]'s [ISupervisor]. */
internal class SupervisorConnector(
    private val context: Context,
    private val scope: CoroutineScope,
) {
    // Accessed only on Dispatchers.Main.immediate, including all ServiceConnection callbacks.
    private var binding: Binding? = null

    suspend fun connect(requestStart: suspend () -> Unit): ISupervisor {
        while (true) {
            val current = withContext(Dispatchers.Main.immediate) {
                binding ?: Binding().also {
                    binding = it
                    it.open()
                }
            }
            val (endpoint, waiting) = withContext(Dispatchers.Main.immediate) {
                current.failure?.let { if (it !is RetryBinding) throw it }
                current.endpoint() to current.connected
            }
            if (endpoint != null) return endpoint
            requestStart()
            try {
                val connected = waiting.await()
                val valid = withContext(Dispatchers.Main.immediate) {
                    current.failure?.let { throw it }
                    binding === current && current.endpoint() === connected
                }
                if (valid) return connected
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

        fun endpoint(): ISupervisor? = value?.takeIf { it.asBinder().isBinderAlive }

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
        val RETRY_DELAY = 0.25.seconds
    }
}
