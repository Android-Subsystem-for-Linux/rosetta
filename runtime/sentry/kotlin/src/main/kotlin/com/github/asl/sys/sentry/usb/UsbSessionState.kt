package com.github.asl.sys.sentry.usb

import com.github.asl.process.ForegroundLease
import com.github.asl.sys.sentry.gobind.proxy.USBDeviceSnapshot
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Pure level-triggered open-FD counter and foreground-service lease tracker for [UsbHostSession].
 */
internal class UsbFgsLeaseTracker(
    parentScope: CoroutineScope,
    private val acquireLease: suspend (onRevoked: () -> Unit) -> ForegroundLease?,
    private val onLeaseUnavailable: () -> Unit = {},
) {
    private class ActiveLease(val token: Any, val lease: ForegroundLease)

    private val trackerScope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val fgsMutex = Mutex()
    private val activeOpenFds = AtomicInteger(0)
    private var fgsLease: ActiveLease? = null

    @Volatile
    var isClosed: Boolean = false
        private set

    /**
     * Records a newly opened FD and ensures a foreground lease is active. Rolls back the count and
     * returns `false` if the tracker closed concurrently; rolls back and rethrows on cancellation.
     */
    suspend fun onFdOpened(): Boolean {
        if (isClosed) return false
        activeOpenFds.incrementAndGet()
        try {
            syncFgsLease()
            if (isClosed) {
                rollbackOpen()
                return false
            }
            return true
        } catch (err: Throwable) {
            rollbackOpen()
            throw err
        }
    }

    suspend fun rollbackOpen() {
        withContext(NonCancellable) {
            activeOpenFds.updateAndGet { current ->
                if (current > 0) current - 1 else 0
            }
            syncFgsLease()
        }
    }

    fun onFdClosed() {
        val remaining = activeOpenFds.updateAndGet { current ->
            if (current > 0) current - 1 else 0
        }
        if (remaining == 0 && !isClosed) {
            trackerScope.launch { syncFgsLease() }
        }
    }

    suspend fun close() {
        withContext(NonCancellable) {
            isClosed = true
            fgsMutex.withLock {
                isClosed = true
                releaseFgsLeaseLocked()
            }
            trackerScope.coroutineContext.job.cancelAndJoin()
        }
    }

    private suspend fun syncFgsLease() {
        fgsMutex.withLock {
            val want = !isClosed && activeOpenFds.get() > 0
            if (!want) {
                releaseFgsLeaseLocked()
                return@withLock
            }
            if (fgsLease != null) return@withLock
            val token = Any()
            val revoked = AtomicBoolean(false)
            val lease = acquireLease {
                revoked.set(true)
                trackerScope.launch {
                    fgsMutex.withLock {
                        if (fgsLease?.token === token) {
                            fgsLease = null
                        }
                    }
                }
            }
            if (lease == null) {
                onLeaseUnavailable()
                return@withLock
            }
            if (isClosed || activeOpenFds.get() == 0 || revoked.get()) {
                withContext(NonCancellable) { lease.release() }
                return@withLock
            }
            fgsLease = ActiveLease(token, lease)
        }
    }

    private suspend fun releaseFgsLeaseLocked() = withContext(NonCancellable) {
        val active = fgsLease ?: return@withContext
        fgsLease = null
        active.lease.release()
    }
}

/**
 * Pure ordered hotplug event queue with single-start observation and idempotent input shutdown.
 */
internal class UsbHotplugQueue {
    private sealed interface Event {
        data class Attached(val snapshot: USBDeviceSnapshot) : Event

        data class Detached(val deviceId: Long) : Event
    }

    private val events = Channel<Event>(Channel.UNLIMITED)
    private val inputsShutDown = AtomicBoolean(false)
    private val observeLock = Any()
    private var observeStarted = false
    private var observeJob: Job? = null
    private var closed = false

    fun enqueueAttached(snapshot: USBDeviceSnapshot): Boolean =
        events.trySend(Event.Attached(snapshot)).isSuccess

    fun enqueueDetached(deviceId: Long): Boolean =
        events.trySend(Event.Detached(deviceId)).isSuccess

    fun startObserving(
        scope: CoroutineScope,
        dispatcher: CoroutineDispatcher,
        onAttached: suspend (USBDeviceSnapshot) -> Unit,
        onDetached: suspend (Long) -> Unit,
        onError: (Throwable) -> Unit = {},
    ) {
        synchronized(observeLock) {
            if (closed || observeStarted) return
            observeStarted = true
            observeJob = scope.launch(dispatcher) {
                for (event in events) {
                    try {
                        when (event) {
                            is Event.Attached -> onAttached(event.snapshot)
                            is Event.Detached -> onDetached(event.deviceId)
                        }
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (err: Throwable) {
                        onError(err)
                    }
                }
            }
        }
    }

    fun beginShutdown(shutdownInputs: () -> Unit) {
        if (inputsShutDown.compareAndSet(false, true)) {
            shutdownInputs()
        }
    }

    fun close(shutdownInputs: () -> Unit) {
        beginShutdown(shutdownInputs)
        val job = synchronized(observeLock) {
            closed = true
            observeJob.also { observeJob = null }
        }
        events.close()
        job?.cancel()
    }
}
