package com.github.asl.sys.sentry.power

import android.content.Context
import android.os.SystemClock
import android.util.Log
import com.github.asl.sys.sentry.gobind.proxy.PowerSupplySnapshot
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.channels.ChannelResult
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull

/**
 * In-process Android power supply session owned by `SentryService`.
 *
 * Registers host listeners before capturing [initialSnapshot], coalesces telemetry jitter through
 * [PowerSupplyCoalescer], and schedules 30 s peripheral polling only while battery-bearing
 * peripherals are attached (zero idle timers otherwise).
 */
internal class PowerSupplySession private constructor(
    val initialSnapshot: PowerSupplySnapshot,
    private val initialCapturedAtMs: Long,
    private val monitor: PowerSupplyMonitor,
    private val updates: Channel<Unit>,
) : AutoCloseable {
    private val lock = Any()
    private var started = false
    private var closed = false
    private var observeJob: Job? = null

    fun startObserving(scope: CoroutineScope, onUpdated: suspend (PowerSupplySnapshot) -> Unit) {
        synchronized(lock) {
            if (closed || started) return
            started = true
            observeJob = scope.launch(Dispatchers.IO) {
                runObserveLoop(onUpdated)
            }
        }
    }

    override fun close() {
        val job: Job?
        synchronized(lock) {
            if (closed) return
            closed = true
            job = observeJob
            observeJob = null
        }
        updates.close()
        job?.cancel()
        runCatching { monitor.close() }.onFailure {}
    }

    private suspend fun runObserveLoop(onUpdated: suspend (PowerSupplySnapshot) -> Unit) =
        coroutineScope {
            val coalescer = PowerSupplyCoalescer(initialSnapshot, initialCapturedAtMs)
            var pollJob: Job? = null
            var pendingFlushAtMs: Long? = null

            fun syncPeripheralPolling(hasPeripherals: Boolean) {
                if (hasPeripherals && pollJob == null) {
                    pollJob = launch {
                        while (isActive) {
                            delay(PERIPHERAL_POLL_INTERVAL)
                            updates.trySend(Unit)
                        }
                    }
                } else if (!hasPeripherals && pollJob != null) {
                    pollJob?.cancel()
                    pollJob = null
                }
            }

            syncPeripheralPolling(initialSnapshot.peripherals.isNotEmpty())
            try {
                while (isActive && !isSessionClosed()) {
                    val received = awaitNextSignal(pendingFlushAtMs)
                    if (isSessionClosed() || (received != null && !received.isSuccess)) break
                    val nowMs = SystemClock.elapsedRealtime()
                    val decision = if (received == null) {
                        coalescer.flushPending(nowMs)
                    } else {
                        val snapshot = captureSafely() ?: continue
                        syncPeripheralPolling(snapshot.peripherals.isNotEmpty())
                        coalescer.offer(snapshot, nowMs)
                    }
                    pendingFlushAtMs = applyDecision(decision, coalescer, nowMs, onUpdated)
                }
            } finally {
                pollJob?.cancel()
            }
        }

    private fun isSessionClosed(): Boolean = synchronized(lock) { closed }

    private suspend fun awaitNextSignal(pendingFlushAtMs: Long?): ChannelResult<Unit>? =
        if (pendingFlushAtMs != null) {
            val waitMs = (pendingFlushAtMs - SystemClock.elapsedRealtime()).coerceAtLeast(1L)
            withTimeoutOrNull(waitMs.milliseconds) { updates.receiveCatching() }
        } else {
            updates.receiveCatching()
        }

    private fun captureSafely(): PowerSupplySnapshot? = try {
        monitor.captureSnapshot()
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (error: Throwable) {
        Log.w(TAG, "Sampling host power supply state failed; keeping previous snapshot", error)
        null
    }

    private suspend fun applyDecision(
        decision: PowerSupplyCoalescer.Decision,
        coalescer: PowerSupplyCoalescer,
        nowMs: Long,
        onUpdated: suspend (PowerSupplySnapshot) -> Unit,
    ): Long? = when (decision) {
        PowerSupplyCoalescer.Decision.Drop -> null

        is PowerSupplyCoalescer.Decision.Defer -> nowMs + decision.delayMs

        is PowerSupplyCoalescer.Decision.PublishNow -> {
            try {
                onUpdated(decision.snapshot)
                coalescer.markPublished(decision.snapshot, SystemClock.elapsedRealtime())
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                Log.w(TAG, "Pushing power supply snapshot to Sentry failed", error)
            }
            null
        }
    }

    companion object {
        private const val TAG = "AslSentryPower"
        private val PERIPHERAL_POLL_INTERVAL = 30.seconds

        suspend fun open(context: Context): PowerSupplySession {
            val updates = Channel<Unit>(Channel.CONFLATED)
            val monitor = PowerSupplyMonitor(context.applicationContext) {
                updates.trySend(Unit)
            }
            val initialSnapshot = try {
                withContext(Dispatchers.IO) { monitor.start() }
            } catch (error: Throwable) {
                updates.close()
                runCatching { monitor.close() }.onFailure {}
                throw error
            }
            return PowerSupplySession(
                initialSnapshot = initialSnapshot,
                initialCapturedAtMs = SystemClock.elapsedRealtime(),
                monitor = monitor,
                updates = updates,
            )
        }
    }
}
