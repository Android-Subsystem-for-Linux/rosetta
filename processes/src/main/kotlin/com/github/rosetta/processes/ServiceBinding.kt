package com.github.rosetta.processes

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.IInterface
import android.os.RemoteException
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout

/** Mechanical AMS connection. No process identity, role routing, owner or DAO. */
internal class ServiceBinding<T : IInterface>(
    private val context: Context,
    private val intent: Intent,
    private val flags: Int,
    private val decode: (IBinder) -> T,
    private val stopEndpoint: (T) -> Unit,
    private val onDeath: suspend () -> Unit,
    parentScope: CoroutineScope,
) : AutoCloseable {
    private val scope =
        CoroutineScope(
            parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext[Job]),
        )
    private val connected = CompletableDeferred<T>()
    private val departed = CompletableDeferred<Unit>()
    private val stopRequested = AtomicBoolean(false)
    private val deathReported = AtomicBoolean(false)
    private val released = AtomicBoolean(false)

    private val registered = AtomicBoolean(false)

    @Volatile var endpoint: T? = null
        private set

    private val deathRecipient = IBinder.DeathRecipient { finish() }

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            val remote = decode(binder)
            if (deathReported.get() || released.get()) {
                if (stopRequested.get()) runCatching { stopEndpoint(remote) }
                unbind()
                return
            }
            endpoint = remote
            try {
                binder.linkToDeath(deathRecipient, 0)
            } catch (_: RemoteException) {
                finish()
            }
            connected.complete(remote)
            if (stopRequested.get()) stop()
        }
        override fun onServiceDisconnected(name: ComponentName) {
            if (endpoint?.asBinder()?.isBinderAlive != true) finish()
        }
        override fun onBindingDied(name: ComponentName) {
            connected.completeExceptionally(IllegalStateException("AMS binding died"))
            if (endpoint?.asBinder()?.isBinderAlive != true) finish()
        }
        override fun onNullBinding(name: ComponentName) {
            connected.completeExceptionally(IllegalStateException("Service returned null Binder"))
            stopRequested.set(true)
            unbind()
            // No published endpoint; retain the reservation unless absence is established.
            scope.launch {
                context.stopService(intent)
            }
        }
    }

    suspend fun connect(): T {
        var established = false
        try {
            registered.set(context.bindService(intent, connection, flags))
            if (!registered.get()) {
                runCatching { context.unbindService(connection) }
                finish()
                error("AMS rejected binding")
            }
            if (released.get()) unbind()
            return awaitConnected().also { established = true }
        } finally {
            if (!established) stop()
        }
    }

    suspend fun awaitConnected(): T = withTimeout(CONNECT_TIMEOUT_MS) { connected.await() }.also {
        check(!stopRequested.get() && !released.get() && it.asBinder().isBinderAlive) {
            "Service stopped during connection"
        }
    }

    suspend fun <R> call(timeoutMs: Long = CALL_TIMEOUT_MS, action: () -> R): R {
        val job = scope.async { action() }
        var completed = false
        try {
            return withTimeout(timeoutMs) { job.await() }.also { completed = true }
        } finally {
            if (!completed) {
                job.cancel()
                stop()
            }
        }
    }

    fun stop() {
        stopRequested.set(true)
        val target = endpoint ?: return // Late delivery completes the same stop path.
        scope.launch {
            runCatching { stopEndpoint(target) }
            unbind()
            if (!target.asBinder().isBinderAlive) finish()
        }
    }

    suspend fun awaitDeath(timeoutMs: Long = DEATH_TIMEOUT_MS) {
        withTimeout(timeoutMs) { departed.await() }
    }

    private fun finish() {
        if (endpoint?.asBinder()?.isBinderAlive == true ||
            !deathReported.compareAndSet(false, true)
        ) {
            return
        }
        unbind()
        scope.launch {
            try {
                onDeath()
            } finally {
                departed.complete(Unit)
                connected.completeExceptionally(IllegalStateException("Service died"))
                close()
            }
        }
    }

    private fun unbind() {
        if (registered.compareAndSet(true, false)) {
            runCatching { context.unbindService(connection) }
        }
    }

    // Release this holder; stop() is the separate request to terminate the Service.
    override fun close() {
        if (!released.compareAndSet(false, true)) return
        unbind()
        endpoint?.asBinder()?.let { binder ->
            runCatching { binder.unlinkToDeath(deathRecipient, 0) }
        }
        connected.completeExceptionally(IllegalStateException("Binding released"))
        scope.cancel()
    }
    private companion object {
        const val CONNECT_TIMEOUT_MS = 15_000L
        const val CALL_TIMEOUT_MS = 30_000L
        const val DEATH_TIMEOUT_MS = 20_000L
    }
}
