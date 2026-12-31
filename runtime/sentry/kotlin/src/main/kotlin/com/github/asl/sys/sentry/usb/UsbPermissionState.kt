package com.github.asl.sys.sentry.usb

import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeMark
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.cancel
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withTimeoutOrNull

private val USB_PERMISSION_INSTANCE_SEQ = AtomicInteger(0)

/** Builds a per-process, per-instance broadcast action so sibling Sentry UIDs stay isolated. */
internal fun uniqueUsbPermissionAction(packageName: String, pid: Int): String =
    "$packageName.action.USB_PERMISSION.$pid.${USB_PERMISSION_INSTANCE_SEQ.incrementAndGet()}"

/**
 * Pure concurrency and policy gate for per-device USB permission prompts:
 * - Single-flight coalescing per `deviceId` (cancelling one caller does not cancel siblings)
 * - Global prompt serialization via [promptMutex] (prevents SystemUI dialog stomping)
 * - Immediate detach unblocking so a detached device never stalls [promptMutex]
 * - Explicit-denial suppression for the attachment lifetime + monotonic timeout backoff
 */
internal class UsbPermissionGate(
    private val promptTimeout: Duration = DEFAULT_PROMPT_TIMEOUT,
    private val timeoutBackoff: Duration = DEFAULT_TIMEOUT_BACKOFF,
    private val timeSource: TimeSource = TimeSource.Monotonic,
) : AutoCloseable {
    private sealed interface PromptOutcome {
        data object Granted : PromptOutcome

        data object Denied : PromptOutcome

        data object Detached : PromptOutcome
    }

    private val promptScope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val promptMutex = Mutex()
    private val nextRequestId = AtomicInteger(1)
    private val pendingByDevice = ConcurrentHashMap<Int, Deferred<Boolean>>()
    private val pendingByRequest = ConcurrentHashMap<Int, CompletableDeferred<PromptOutcome>>()
    private val activeRequestByDevice = ConcurrentHashMap<Int, Int>()
    private val explicitlyDenied = ConcurrentHashMap.newKeySet<Int>()
    private val timeoutBackoffUntil = ConcurrentHashMap<Int, TimeMark>()
    private val closed = AtomicBoolean(false)

    suspend fun ensurePermission(
        deviceId: Int,
        hasPermission: () -> Boolean,
        isAttached: () -> Boolean = { true },
        dispatchPrompt: (requestId: Int) -> Unit,
    ): Boolean {
        if (closed.get()) return false
        if (hasPermission()) {
            clearSuppression(deviceId)
            return true
        }
        if (explicitlyDenied.contains(deviceId)) {
            return false
        }
        val backoffUntil = timeoutBackoffUntil[deviceId]
        if (backoffUntil != null && backoffUntil.hasNotPassedNow()) {
            return false
        }

        var created = false
        val entry = pendingByDevice.computeIfAbsent(deviceId) {
            created = true
            promptScope.async(start = CoroutineStart.LAZY) {
                runCoalescedPrompt(deviceId, hasPermission, isAttached, dispatchPrompt)
            }
        }
        if (created) {
            entry.invokeOnCompletion { pendingByDevice.remove(deviceId, entry) }
            entry.start()
        }
        return entry.await()
    }

    fun onPermissionResult(requestId: Int, granted: Boolean) {
        val outcome = if (granted) PromptOutcome.Granted else PromptOutcome.Denied
        pendingByRequest.remove(requestId)?.complete(outcome)
    }

    fun onDeviceDetached(deviceId: Int) {
        clearSuppression(deviceId)
        activeRequestByDevice.remove(deviceId)?.let { reqId ->
            pendingByRequest.remove(reqId)?.complete(PromptOutcome.Detached)
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        for (deferred in pendingByRequest.values) {
            deferred.complete(PromptOutcome.Detached)
        }
        pendingByRequest.clear()
        activeRequestByDevice.clear()
        promptScope.cancel()
        pendingByDevice.clear()
        explicitlyDenied.clear()
        timeoutBackoffUntil.clear()
    }

    private suspend fun runCoalescedPrompt(
        deviceId: Int,
        hasPermission: () -> Boolean,
        isAttached: () -> Boolean,
        dispatchPrompt: (requestId: Int) -> Unit,
    ): Boolean = try {
        promptMutex.withLock {
            if (closed.get()) return@withLock false
            if (hasPermission()) {
                clearSuppression(deviceId)
                return@withLock true
            }
            if (explicitlyDenied.contains(deviceId)) {
                return@withLock false
            }
            runPromptLocked(deviceId, isAttached, dispatchPrompt)
        }
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Throwable) {
        false
    }

    private suspend fun runPromptLocked(
        deviceId: Int,
        isAttached: () -> Boolean,
        dispatchPrompt: (requestId: Int) -> Unit,
    ): Boolean {
        val reqId = nextRequestId.getAndIncrement()
        val resultDeferred = CompletableDeferred<PromptOutcome>()
        pendingByRequest[reqId] = resultDeferred
        activeRequestByDevice[deviceId] = reqId
        try {
            if (!isAttached()) {
                return false
            }
            dispatchPrompt(reqId)
            val outcome = withTimeoutOrNull(promptTimeout) { resultDeferred.await() }
            return when (outcome) {
                PromptOutcome.Granted -> {
                    clearSuppression(deviceId)
                    true
                }

                PromptOutcome.Denied -> {
                    explicitlyDenied.add(deviceId)
                    timeoutBackoffUntil.remove(deviceId)
                    false
                }

                PromptOutcome.Detached -> false

                null -> {
                    timeoutBackoffUntil[deviceId] = timeSource.markNow() + timeoutBackoff
                    false
                }
            }
        } finally {
            activeRequestByDevice.remove(deviceId, reqId)
            pendingByRequest.remove(reqId, resultDeferred)
        }
    }

    private fun clearSuppression(deviceId: Int) {
        explicitlyDenied.remove(deviceId)
        timeoutBackoffUntil.remove(deviceId)
    }

    private companion object {
        val DEFAULT_PROMPT_TIMEOUT: Duration = 60.seconds
        val DEFAULT_TIMEOUT_BACKOFF: Duration = 10.seconds
    }
}
