package com.github.asl.process

import android.app.ActivityManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.os.IBinder
import android.os.RemoteException
import com.github.asl.binder.BinderRpc
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import com.github.asl.parcel.process.EmployeeId
import java.util.concurrent.TimeoutException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.asExecutor
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull

/** Mechanical AMS connection; the birth ID guards stop requests, with no trade/owner/DAO routing. */
class ServiceBinding(
    private val context: Context,
    private val intent: Intent,
    private val flags: Int,
    private val expectedId: EmployeeId,
    private val onDeath: suspend (ServiceBinding) -> Unit,
    parentScope: CoroutineScope,
) : AutoCloseable {
    private val scope =
        CoroutineScope(
            parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
        )
    private val connected = CompletableDeferred<EmployeeControl>()
    private val departed = CompletableDeferred<Unit>()
    private val stopRequested = AtomicBoolean(false)
    private val deathReported = AtomicBoolean(false)
    private val released = AtomicBoolean(false)

    private val registered = AtomicBoolean(false)

    @Volatile var endpoint: EmployeeControl? = null
        private set

    @Volatile private var deathHandle: DeathHandle? = null

    private val connection = object : ServiceConnection {
        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            val remote = EmployeeControlBinder.asClient(binder)
            if (deathReported.get() || released.get()) {
                if (stopRequested.get()) runCatching { remote.stop(expectedId) }.onFailure {}
                unbind()
                return
            }
            endpoint = remote
            val handle = try {
                binder.linkDeathHandle { finish() }
            } catch (_: RemoteException) {
                finish()
                return
            }
            deathHandle = handle
            if (released.get()) {
                handle.close()
                unbind()
                return
            }
            connected.complete(remote)
            if (stopRequested.get()) stop()
        }

        override fun onServiceDisconnected(name: ComponentName) {
            if (BinderRpc.binderOrNull(endpoint)?.isBinderAlive != true) finish()
        }

        override fun onBindingDied(name: ComponentName) {
            connected.completeExceptionally(IllegalStateException("AMS binding died"))
            if (BinderRpc.binderOrNull(endpoint)?.isBinderAlive != true) finish()
        }

        override fun onNullBinding(name: ComponentName) {
            connected.completeExceptionally(IllegalStateException("Service returned null Binder"))
            stopRequested.set(true)
            unbind()
            // No published endpoint; retain the reservation unless absence is established.
            context.stopService(intent)
        }
    }

    suspend fun connect(): EmployeeControl {
        var established = false
        try {
            if (flags and Context.BIND_AUTO_CREATE == 0 && originalServiceAbsent()) {
                finish()
                error("Original AMS Service is no longer running")
            }
            registered.set(context.bindService(intent, flags, BINDING_EXECUTOR, connection))
            if (!registered.get()) {
                runCatching { context.unbindService(connection) }.onFailure {}
                finish()
                error("AMS rejected binding")
            }
            if (released.get()) unbind()
            return awaitConnected().also { established = true }
        } finally {
            if (!established) {
                stop()
                if (!deathReported.get() && endpoint == null) {
                    unbind()
                    runCatching { context.stopService(intent) }.onFailure {}
                    if (flags and Context.BIND_AUTO_CREATE == 0 && originalServiceAbsent()) {
                        finish()
                    } else {
                        reapUnconnectedService()
                    }
                }
            }
        }
    }

    /**
     * Ensures an unbound pre-connection binding still reports death once AMS confirms
     * the target service/process is gone, preventing permanent component-slot leaks while
     * avoiding premature slot reuse during an in-flight BIND_AUTO_CREATE process spawn.
     */
    private fun reapUnconnectedService() {
        scope.launch(Dispatchers.Default) {
            if (flags and Context.BIND_AUTO_CREATE != 0) {
                delay(UNCONNECTED_SETTLE_DELAY)
            }
            while (!deathReported.get() && !released.get() && endpoint == null) {
                if (originalServiceAbsent()) {
                    finish()
                    return@launch
                }
                runCatching { context.stopService(intent) }.onFailure {}
                delay(UNCONNECTED_POLL_INTERVAL)
            }
        }
    }

    private fun originalServiceAbsent(): Boolean {
        val component = intent.component ?: return false
        val activityManager = context.getSystemService(ActivityManager::class.java) ?: return false

        // Since API26 this public API reports only the caller's own Services.
        @Suppress("DEPRECATION")
        val services = activityManager.getRunningServices(Int.MAX_VALUE) ?: return false
        if (services.any { it.service == component }) return false

        @Suppress("DEPRECATION") // The flags object overload starts at API33.
        val processName = context.packageManager.getServiceInfo(component, 0).processName
        val processes = activityManager.runningAppProcesses ?: return false
        return processes.none {
            it.uid == context.applicationInfo.uid && it.processName == processName
        }
    }

    suspend fun awaitConnected(): EmployeeControl = withTimeout(CONNECT_TIMEOUT) {
        connected.await()
    }.also {
        check(!stopRequested.get() && !released.get() && BinderRpc.binderOf(it).isBinderAlive) {
            "Service stopped during connection"
        }
    }

    /** Observe without recreation first; retain an existing Service after birth validation. */
    fun retain() {
        if (flags and Context.BIND_AUTO_CREATE != 0) return
        check(!released.get() && !stopRequested.get())
        check(
            context.bindService(
                intent,
                flags or Context.BIND_AUTO_CREATE,
                BINDING_EXECUTOR,
                connection,
            ),
        ) {
            "AMS rejected the validated Service retention"
        }
    }

    private class CallResult<R>(val value: R)

    suspend fun <R> call(timeout: Duration = CALL_TIMEOUT, action: suspend () -> R): R {
        val result = withTimeoutOrNull(timeout) { CallResult(action()) }
        if (result == null) {
            stop()
            throw TimeoutException("Employee call timed out after $timeout")
        }
        return result.value
    }

    fun stop() {
        stopRequested.set(true)
        val target = endpoint ?: return // Late delivery completes the same stop path.
        // EmployeeControl.stop is oneway; teardown must still send it after the owner Job is cancelled.
        // Retain importance while the remote cleans up; finish() unbinds on Binder death.
        runCatching { target.stop(expectedId) }.onFailure {}
        if (!BinderRpc.binderOf(target).isBinderAlive) finish()
    }

    suspend fun awaitDeath(timeout: Duration = DEATH_TIMEOUT) {
        withTimeout(timeout) { departed.await() }
    }

    private fun finish() {
        if (BinderRpc.binderOrNull(endpoint)?.isBinderAlive == true ||
            !deathReported.compareAndSet(false, true)
        ) {
            return
        }
        unbind()
        // Retirement may query this connection while releasing dependent bindings.
        // Publish its failure before invoking the callback to avoid a dependency cycle.
        connected.completeExceptionally(IllegalStateException("Service died"))
        scope.launch {
            try {
                onDeath(this@ServiceBinding)
            } finally {
                departed.complete(Unit)
                close()
            }
        }
    }

    private fun unbind() {
        if (registered.compareAndSet(true, false)) {
            runCatching { context.unbindService(connection) }.onFailure {}
        }
    }

    // Release this holder; stop() is the separate request to terminate the Service.
    override fun close() {
        if (!released.compareAndSet(false, true)) return
        unbind()
        deathHandle?.close()
        deathHandle = null
        connected.completeExceptionally(IllegalStateException("Binding released"))
        scope.cancel()
    }

    private companion object {
        val BINDING_EXECUTOR = Dispatchers.Default.asExecutor()
        val CONNECT_TIMEOUT = 15.seconds
        val CALL_TIMEOUT = 30.seconds
        val DEATH_TIMEOUT = 20.seconds
        val UNCONNECTED_SETTLE_DELAY = 0.5.seconds
        val UNCONNECTED_POLL_INTERVAL = 0.2.seconds
    }
}
