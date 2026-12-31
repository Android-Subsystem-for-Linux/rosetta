package com.github.asl.sys.sentry.usb

import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TimeMark
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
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
 * - Immediate detach unblocking so a detached device never stalls [promptMutex] or callers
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

    private class DevicePrompt(val deviceId: Int) {
        val result = CompletableDeferred<Boolean>()
        lateinit var job: Job
        var requestId: Int = 0
        var outcomeDeferred: CompletableDeferred<PromptOutcome>? = null
        var detached: Boolean = false
    }

    private val promptJob = SupervisorJob()
    private val promptScope = CoroutineScope(promptJob + Dispatchers.IO)
    private val promptMutex = Mutex()

    // Strict leaf lock guarding in-memory maps/flags only; never held across callbacks,
    // promptMutex, or CompletableDeferred.complete().
    private val stateLock = Any()
    private var nextRequestId = 1
    private val pendingByDevice = HashMap<Int, DevicePrompt>()
    private val pendingByRequest = HashMap<Int, DevicePrompt>()
    private val explicitlyDenied = HashSet<Int>()
    private val timeoutBackoffUntil = HashMap<Int, TimeMark>()
    private var closed = false

    suspend fun ensurePermission(
        deviceId: Int,
        hasPermission: () -> Boolean,
        isAttached: () -> Boolean = { true },
        dispatchPrompt: (requestId: Int) -> Unit,
    ): Boolean {
        if (synchronized(stateLock) { closed }) return false
        if (hasPermission()) {
            synchronized(stateLock) { clearSuppressionLocked(deviceId) }
            return true
        }
        var created = false
        val prompt = synchronized(stateLock) {
            if (closed || isSuppressedLocked(deviceId)) return false
            pendingByDevice[deviceId] ?: run {
                created = true
                DevicePrompt(deviceId).also { createdPrompt ->
                    createdPrompt.job = promptScope.launch(start = CoroutineStart.LAZY) {
                        val granted = runCoalescedPrompt(
                            createdPrompt,
                            hasPermission,
                            isAttached,
                            dispatchPrompt,
                        )
                        createdPrompt.result.complete(granted)
                    }
                    pendingByDevice[deviceId] = createdPrompt
                }
            }
        }
        if (created) {
            prompt.job.invokeOnCompletion {
                synchronized(stateLock) { removePendingLocked(prompt) }
                prompt.result.complete(false)
            }
            prompt.job.start()
        }
        return prompt.result.await()
    }

    fun onPermissionResult(requestId: Int, granted: Boolean) {
        val deferred = synchronized(stateLock) {
            pendingByRequest.remove(requestId)?.outcomeDeferred
        } ?: return
        deferred.complete(if (granted) PromptOutcome.Granted else PromptOutcome.Denied)
    }

    fun onDeviceDetached(deviceId: Int) {
        var outcomeDeferred: CompletableDeferred<PromptOutcome>? = null
        var queuedJob: Job? = null
        var result: CompletableDeferred<Boolean>? = null
        synchronized(stateLock) {
            clearSuppressionLocked(deviceId)
            val prompt = pendingByDevice.remove(deviceId) ?: return
            prompt.detached = true
            if (prompt.requestId != 0) {
                pendingByRequest.remove(prompt.requestId)
                outcomeDeferred = prompt.outcomeDeferred
            } else {
                queuedJob = prompt.job
            }
            result = prompt.result
        }
        outcomeDeferred?.complete(PromptOutcome.Detached)
        queuedJob?.cancel()
        result?.complete(false)
    }

    override fun close() {
        val outcomes = ArrayList<CompletableDeferred<PromptOutcome>>()
        val results = ArrayList<CompletableDeferred<Boolean>>()
        synchronized(stateLock) {
            if (closed) return
            closed = true
            for (prompt in pendingByDevice.values) {
                prompt.detached = true
                prompt.outcomeDeferred?.let(outcomes::add)
                results.add(prompt.result)
            }
            pendingByDevice.clear()
            pendingByRequest.clear()
            explicitlyDenied.clear()
            timeoutBackoffUntil.clear()
        }
        for (deferred in outcomes) {
            deferred.complete(PromptOutcome.Detached)
        }
        for (result in results) {
            result.complete(false)
        }
        promptJob.cancel()
    }

    private suspend fun runCoalescedPrompt(
        prompt: DevicePrompt,
        hasPermission: () -> Boolean,
        isAttached: () -> Boolean,
        dispatchPrompt: (requestId: Int) -> Unit,
    ): Boolean = try {
        promptMutex.withLock {
            if (synchronized(stateLock) { closed || prompt.detached }) {
                return@withLock false
            }
            if (hasPermission()) {
                return@withLock synchronized(stateLock) {
                    if (closed || prompt.detached) return@synchronized false
                    clearSuppressionLocked(prompt.deviceId)
                    removePendingLocked(prompt)
                    true
                }
            }
            val blocked = synchronized(stateLock) {
                closed || prompt.detached || isSuppressedLocked(prompt.deviceId)
            }
            if (blocked) {
                return@withLock false
            }
            runPromptLocked(prompt, isAttached, dispatchPrompt)
        }
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (_: Throwable) {
        false
    }

    private suspend fun runPromptLocked(
        prompt: DevicePrompt,
        isAttached: () -> Boolean,
        dispatchPrompt: (requestId: Int) -> Unit,
    ): Boolean {
        var reqId = 0
        try {
            if (!isAttached()) {
                return false
            }
            val registered = synchronized(stateLock) {
                if (closed || prompt.detached) return@synchronized null
                val id = nextRequestId++
                val deferred = CompletableDeferred<PromptOutcome>()
                prompt.requestId = id
                prompt.outcomeDeferred = deferred
                pendingByRequest[id] = prompt
                id to deferred
            } ?: return false
            reqId = registered.first
            dispatchPrompt(reqId)
            val outcome = withTimeoutOrNull(promptTimeout) { registered.second.await() }
            return commitOutcome(prompt, outcome)
        } finally {
            synchronized(stateLock) {
                if (reqId != 0 && pendingByRequest[reqId] === prompt) {
                    pendingByRequest.remove(reqId)
                }
                removePendingLocked(prompt)
            }
        }
    }

    private fun commitOutcome(prompt: DevicePrompt, outcome: PromptOutcome?): Boolean =
        synchronized(stateLock) {
            removePendingLocked(prompt)
            if (closed || prompt.detached) return false
            when (outcome) {
                PromptOutcome.Granted -> {
                    clearSuppressionLocked(prompt.deviceId)
                    true
                }

                PromptOutcome.Denied -> {
                    explicitlyDenied.add(prompt.deviceId)
                    timeoutBackoffUntil.remove(prompt.deviceId)
                    false
                }

                PromptOutcome.Detached -> false

                null -> {
                    timeoutBackoffUntil[prompt.deviceId] = timeSource.markNow() + timeoutBackoff
                    false
                }
            }
        }

    private fun isSuppressedLocked(deviceId: Int): Boolean {
        if (explicitlyDenied.contains(deviceId)) return true
        val backoffUntil = timeoutBackoffUntil[deviceId]
        return backoffUntil != null && backoffUntil.hasNotPassedNow()
    }

    private fun removePendingLocked(prompt: DevicePrompt) {
        if (pendingByDevice[prompt.deviceId] === prompt) {
            pendingByDevice.remove(prompt.deviceId)
        }
    }

    private fun clearSuppressionLocked(deviceId: Int) {
        explicitlyDenied.remove(deviceId)
        timeoutBackoffUntil.remove(deviceId)
    }

    private companion object {
        val DEFAULT_PROMPT_TIMEOUT: Duration = 60.seconds
        val DEFAULT_TIMEOUT_BACKOFF: Duration = 10.seconds
    }
}
