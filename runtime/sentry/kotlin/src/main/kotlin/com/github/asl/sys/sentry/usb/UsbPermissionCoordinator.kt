package com.github.asl.sys.sentry.usb

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Process
import android.util.Log
import androidx.core.content.ContextCompat
import com.github.asl.foundation.os.QueuedWork
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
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

/**
 * Coordinates per-device Android `UsbManager.requestPermission` dialogs within one Sentry process:
 * - Single-flight coalescing per `deviceId` (cancelling one caller does not cancel sibling callers)
 * - Prompt serialization via [promptMutex] (prevents OEM SystemUI dialog stomping)
 * - Immediate detach unblocking so a detached device never stalls [promptMutex]
 * - Per-process, per-instance unique broadcast action so sibling Sentry processes under the same
 *   UID never cross-receive each other's permission callbacks
 * - Explicit-denial suppression for the lifetime of an attachment + short timeout backoff
 */
internal class UsbPermissionCoordinator internal constructor(
    private val hasPermissionFn: (UsbDevice) -> Boolean,
    private val dispatchPrompt: (device: UsbDevice, requestId: Int) -> Unit,
    private val unregisterReceiverFn: () -> Unit,
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val promptTimeout: Duration = DEFAULT_PROMPT_TIMEOUT,
    private val timeoutBackoff: Duration = DEFAULT_TIMEOUT_BACKOFF,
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
    private val timeoutBackoffUntilMs = ConcurrentHashMap<Int, Long>()
    private val closed = AtomicBoolean(false)

    suspend fun ensurePermission(
        device: UsbDevice,
        isAttached: () -> Boolean = { true },
    ): Boolean = ensurePermissionById(
        deviceId = device.deviceId,
        hasPermission = { hasPermissionFn(device) },
        isAttached = isAttached,
        dispatch = { reqId -> dispatchPrompt(device, reqId) },
    )

    internal suspend fun ensurePermissionById(
        deviceId: Int,
        hasPermission: () -> Boolean,
        isAttached: () -> Boolean = { true },
        dispatch: (requestId: Int) -> Unit,
    ): Boolean {
        if (closed.get()) return false
        if (hasPermission()) {
            explicitlyDenied.remove(deviceId)
            timeoutBackoffUntilMs.remove(deviceId)
            return true
        }
        if (explicitlyDenied.contains(deviceId)) {
            return false
        }
        val backoffUntil = timeoutBackoffUntilMs[deviceId]
        if (backoffUntil != null && nowMs() < backoffUntil) {
            return false
        }

        var created = false
        val entry = pendingByDevice.computeIfAbsent(deviceId) {
            created = true
            promptScope.async(start = CoroutineStart.LAZY) {
                runCoalescedPrompt(deviceId, hasPermission, isAttached, dispatch)
            }
        }
        if (created) {
            entry.invokeOnCompletion { pendingByDevice.remove(deviceId, entry) }
            entry.start()
        }
        return entry.await()
    }

    private suspend fun runCoalescedPrompt(
        deviceId: Int,
        hasPermission: () -> Boolean,
        isAttached: () -> Boolean,
        dispatch: (requestId: Int) -> Unit,
    ): Boolean = try {
        promptMutex.withLock {
            if (closed.get()) return@withLock false
            if (hasPermission()) {
                explicitlyDenied.remove(deviceId)
                timeoutBackoffUntilMs.remove(deviceId)
                return@withLock true
            }
            if (explicitlyDenied.contains(deviceId)) {
                return@withLock false
            }
            runPromptLocked(deviceId, isAttached, dispatch)
        }
    } catch (cancel: CancellationException) {
        throw cancel
    } catch (err: Throwable) {
        Log.w(TAG, "USB permission prompt failed for deviceId=$deviceId", err)
        false
    }

    private suspend fun runPromptLocked(
        deviceId: Int,
        isAttached: () -> Boolean,
        dispatch: (requestId: Int) -> Unit,
    ): Boolean {
        val reqId = nextRequestId.getAndIncrement()
        val resultDeferred = CompletableDeferred<PromptOutcome>()
        pendingByRequest[reqId] = resultDeferred
        activeRequestByDevice[deviceId] = reqId
        try {
            if (!isAttached()) {
                return false
            }
            dispatch(reqId)
            val outcome = withTimeoutOrNull(promptTimeout) { resultDeferred.await() }
            return when (outcome) {
                PromptOutcome.Granted -> {
                    explicitlyDenied.remove(deviceId)
                    timeoutBackoffUntilMs.remove(deviceId)
                    true
                }

                PromptOutcome.Denied -> {
                    explicitlyDenied.add(deviceId)
                    timeoutBackoffUntilMs.remove(deviceId)
                    false
                }

                PromptOutcome.Detached -> false

                null -> {
                    timeoutBackoffUntilMs[deviceId] = nowMs() + timeoutBackoff.inWholeMilliseconds
                    false
                }
            }
        } finally {
            activeRequestByDevice.remove(deviceId, reqId)
            pendingByRequest.remove(reqId, resultDeferred)
        }
    }

    internal fun onPermissionResult(requestId: Int, granted: Boolean) {
        val outcome = if (granted) PromptOutcome.Granted else PromptOutcome.Denied
        pendingByRequest.remove(requestId)?.complete(outcome)
    }

    fun onDeviceDetached(deviceId: Int) {
        explicitlyDenied.remove(deviceId)
        timeoutBackoffUntilMs.remove(deviceId)
        activeRequestByDevice.remove(deviceId)?.let { reqId ->
            pendingByRequest.remove(reqId)?.complete(PromptOutcome.Detached)
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        unregisterReceiverFn()
        for (deferred in pendingByRequest.values) {
            deferred.complete(PromptOutcome.Detached)
        }
        pendingByRequest.clear()
        activeRequestByDevice.clear()
        promptScope.cancel()
        pendingByDevice.clear()
        explicitlyDenied.clear()
        timeoutBackoffUntilMs.clear()
    }

    companion object {
        private const val TAG = "AslSentryUsb"
        private const val EXTRA_REQUEST_ID = "com.github.asl.sys.sentry.usb.REQUEST_ID"
        private val DEFAULT_PROMPT_TIMEOUT: Duration = 60.seconds
        private val DEFAULT_TIMEOUT_BACKOFF: Duration = 10.seconds
        private val INSTANCE_SEQ = AtomicInteger(0)

        internal fun uniqueBroadcastAction(
            packageName: String,
            pid: Int = Process.myPid(),
        ): String = "$packageName.action.USB_PERMISSION.$pid.${INSTANCE_SEQ.incrementAndGet()}"

        fun create(context: Context, manager: UsbManager): UsbPermissionCoordinator {
            val action = uniqueBroadcastAction(context.packageName)
            val coordinatorRef = AtomicReference<UsbPermissionCoordinator?>(null)
            val receiver = object : BroadcastReceiver() {
                override fun onReceive(ctx: Context?, intent: Intent?) {
                    if (intent?.action != action) return
                    val reqId = intent.getIntExtra(EXTRA_REQUEST_ID, -1)
                    if (reqId <= 0) return
                    val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                    coordinatorRef.get()?.onPermissionResult(reqId, granted)
                }
            }
            val registered = AtomicBoolean(true)
            ContextCompat.registerReceiver(
                context,
                receiver,
                IntentFilter(action),
                null,
                QueuedWork.handler,
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
            val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
            } else {
                PendingIntent.FLAG_UPDATE_CURRENT
            }
            val coordinator = UsbPermissionCoordinator(
                hasPermissionFn = manager::hasPermission,
                dispatchPrompt = { device, reqId ->
                    val intent = Intent(action).apply {
                        `package` = context.packageName
                        identifier = reqId.toString()
                        putExtra(EXTRA_REQUEST_ID, reqId)
                    }
                    val pi = PendingIntent.getBroadcast(context, reqId, intent, flags)
                    manager.requestPermission(device, pi)
                },
                unregisterReceiverFn = {
                    if (registered.compareAndSet(true, false)) {
                        runCatching { context.unregisterReceiver(receiver) }.onFailure {}
                    }
                },
            )
            coordinatorRef.set(coordinator)
            return coordinator
        }
    }
}
