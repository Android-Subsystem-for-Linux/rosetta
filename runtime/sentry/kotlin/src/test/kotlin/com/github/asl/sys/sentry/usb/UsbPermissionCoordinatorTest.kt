package com.github.asl.sys.sentry.usb

import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlin.time.TestTimeSource
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class UsbPermissionCoordinatorTest {
    @Test
    fun uniqueBroadcastActionIsolatesSiblingProcessesAndInstances() {
        val a = uniqueUsbPermissionAction("com.example.app", pid = 1001)
        val b = uniqueUsbPermissionAction("com.example.app", pid = 1001)
        val c = uniqueUsbPermissionAction("com.example.app", pid = 1002)
        assertTrue(a.startsWith("com.example.app.action.USB_PERMISSION.1001."))
        assertTrue(c.startsWith("com.example.app.action.USB_PERMISSION.1002."))
        assertNotEquals(a, b)
        assertNotEquals(a, c)
    }

    @Test
    fun singleFlightCoalescesConcurrentRequestsAndSuppressesAfterExplicitDenyUntilDetach() =
        runTest {
            val prompts = AtomicInteger(0)
            val requestIds = CopyOnWriteArrayList<Int>()
            val gate = UsbPermissionGate(
                promptTimeout = 500.milliseconds,
                timeoutBackoff = 200.milliseconds,
            )
            val dispatch: (Int) -> Unit = { reqId ->
                prompts.incrementAndGet()
                requestIds.add(reqId)
            }

            val first = async { gate.ensurePermission(42, { false }, dispatchPrompt = dispatch) }
            val second = async { gate.ensurePermission(42, { false }, dispatchPrompt = dispatch) }
            while (requestIds.isEmpty()) {
                delay(5.milliseconds)
            }
            assertEquals(1, prompts.get())
            gate.onPermissionResult(requestIds[0], granted = false)
            assertFalse(first.await())
            assertFalse(second.await())

            // Explicit denial suppresses repeated prompts for the same deviceId attachment.
            assertFalse(gate.ensurePermission(42, { false }, dispatchPrompt = dispatch))
            assertEquals(1, prompts.get())

            // Detach resets suppression so a replugged device can prompt again.
            gate.onDeviceDetached(42)
            val third = async { gate.ensurePermission(42, { false }, dispatchPrompt = dispatch) }
            while (requestIds.size < 2) {
                delay(5.milliseconds)
            }
            assertEquals(2, prompts.get())
            assertTrue(requestIds[1] > requestIds[0])
            gate.onPermissionResult(requestIds[1], granted = true)
            assertTrue(third.await())
            gate.close()
        }

    @Test
    fun timeoutAppliesShortBackoffThenAllowsRetry() = runTest {
        val prompts = AtomicInteger(0)
        val clock = TestTimeSource()
        val requestIds = CopyOnWriteArrayList<Int>()
        val gate = UsbPermissionGate(
            promptTimeout = 20.milliseconds,
            timeoutBackoff = 500.milliseconds,
            timeSource = clock,
        )
        val dispatch: (Int) -> Unit = { reqId ->
            prompts.incrementAndGet()
            requestIds.add(reqId)
        }

        assertFalse(gate.ensurePermission(7, { false }, dispatchPrompt = dispatch))
        assertEquals(1, prompts.get())

        clock += 100.milliseconds
        assertFalse(gate.ensurePermission(7, { false }, dispatchPrompt = dispatch))
        assertEquals(1, prompts.get())

        clock += 500.milliseconds
        val retry = async { gate.ensurePermission(7, { false }, dispatchPrompt = dispatch) }
        while (requestIds.size < 2) {
            delay(5.milliseconds)
        }
        gate.onPermissionResult(requestIds[1], granted = true)
        assertTrue(retry.await())
        assertEquals(2, prompts.get())
        gate.close()
    }

    @Test
    fun detachUnblocksPromptMutexImmediatelyWithoutPoisoningState() = runTest {
        val requestIds = CopyOnWriteArrayList<Pair<Int, Int>>()
        val gate = UsbPermissionGate(
            promptTimeout = 60_000.milliseconds,
            timeoutBackoff = 10_000.milliseconds,
        )

        val dev1 = async {
            gate.ensurePermission(10, { false }) { reqId -> requestIds.add(10 to reqId) }
        }
        while (requestIds.isEmpty()) {
            delay(5.milliseconds)
        }
        val dev2 = async {
            gate.ensurePermission(20, { false }) { reqId -> requestIds.add(20 to reqId) }
        }

        gate.onDeviceDetached(10)
        assertFalse(dev1.await())

        while (requestIds.size < 2) {
            delay(5.milliseconds)
        }
        assertEquals(20, requestIds[1].first)
        gate.onPermissionResult(requestIds[1].second, granted = true)
        assertTrue(dev2.await())

        val dev1Replugged = async {
            gate.ensurePermission(10, { false }) { reqId -> requestIds.add(10 to reqId) }
        }
        while (requestIds.size < 3) {
            delay(5.milliseconds)
        }
        gate.onPermissionResult(requestIds[2].second, granted = true)
        assertTrue(dev1Replugged.await())
        gate.close()
    }

    @Test
    fun cancellingFirstCallerDoesNotCancelCoalescedWaiter() = runTest {
        val requestIds = CopyOnWriteArrayList<Int>()
        val gate = UsbPermissionGate(promptTimeout = 5_000.milliseconds)
        val dispatch: (Int) -> Unit = { reqId -> requestIds.add(reqId) }

        val first = async { gate.ensurePermission(99, { false }, dispatchPrompt = dispatch) }
        while (requestIds.isEmpty()) {
            delay(5.milliseconds)
        }
        val second = async { gate.ensurePermission(99, { false }, dispatchPrompt = dispatch) }
        delay(10.milliseconds)

        first.cancel()
        gate.onPermissionResult(requestIds[0], granted = true)
        assertTrue(second.await())
        gate.close()
    }

    @Test
    fun queuedDeviceDetachedBeforeAcquiringMutexSkipsPromptImmediately() = runTest {
        val requestIds = CopyOnWriteArrayList<Pair<Int, Int>>()
        var dev2Attached = true
        val gate = UsbPermissionGate(
            promptTimeout = 60_000.milliseconds,
            timeoutBackoff = 10_000.milliseconds,
        )

        val dev1 = async {
            gate.ensurePermission(10, { false }) { reqId -> requestIds.add(10 to reqId) }
        }
        while (requestIds.isEmpty()) {
            delay(5.milliseconds)
        }
        val dev2 = async {
            gate.ensurePermission(
                deviceId = 20,
                hasPermission = { false },
                isAttached = { dev2Attached },
            ) { reqId -> requestIds.add(20 to reqId) }
        }
        delay(10.milliseconds)

        // Device 2 detaches while queued behind Device 1's dialog.
        dev2Attached = false
        gate.onDeviceDetached(20)
        gate.onPermissionResult(requestIds[0].second, granted = true)

        assertTrue(dev1.await())
        assertFalse(dev2.await())
        assertEquals(1, requestIds.size)
        gate.close()
    }

    @Test
    fun detachImmediatelyAfterDenialDoesNotLeaveStaleSuppressionOnReplug() = runTest {
        val prompts = AtomicInteger(0)
        val requestIds = CopyOnWriteArrayList<Int>()
        val gate = UsbPermissionGate(
            promptTimeout = 5.seconds,
            timeoutBackoff = 10.seconds,
        )
        // Complete denied and detached back-to-back synchronously inside dispatchPrompt (mirrors
        // Android QueuedWork.handler delivering permission=false + ACTION_USB_DEVICE_DETACHED
        // before Dispatchers.IO resumes the prompt coroutine).
        val first = gate.ensurePermission(42, { false }) { reqId ->
            prompts.incrementAndGet()
            requestIds.add(reqId)
            gate.onPermissionResult(reqId, granted = false)
            gate.onDeviceDetached(42)
        }
        assertFalse(first)
        assertEquals(1, prompts.get())

        // Wait briefly for any old Dispatchers.IO coroutine cleanup to finish, then replug same id.
        delay(20.milliseconds)
        val second = async {
            gate.ensurePermission(42, { false }) { reqId ->
                prompts.incrementAndGet()
                requestIds.add(reqId)
            }
        }
        while (requestIds.size < 2) {
            delay(5.milliseconds)
        }
        gate.onPermissionResult(requestIds[1], granted = true)
        assertTrue(second.await())
        assertEquals(2, prompts.get())
        gate.close()
    }

    @Test
    fun detachImmediatelyAfterGrantReturnsFalseWithoutPoisoningReplug() = runTest {
        val prompts = AtomicInteger(0)
        val gate = UsbPermissionGate(promptTimeout = 5.seconds)
        val first = gate.ensurePermission(55, { false }) { reqId ->
            prompts.incrementAndGet()
            gate.onPermissionResult(reqId, granted = true)
            gate.onDeviceDetached(55)
        }
        assertFalse(first)
        assertEquals(1, prompts.get())

        val second = gate.ensurePermission(55, { false }) { reqId ->
            prompts.incrementAndGet()
            gate.onPermissionResult(reqId, granted = true)
        }
        assertTrue(second)
        assertEquals(2, prompts.get())
        gate.close()
    }

    @Test
    fun detachAfterTimeoutDoesNotLeaveStaleTimeoutBackoff() = runTest {
        val prompts = AtomicInteger(0)
        val clock = TestTimeSource()
        val gate = UsbPermissionGate(
            promptTimeout = 0.milliseconds,
            timeoutBackoff = 60.seconds,
            timeSource = clock,
        )
        // Detach fires synchronously while promptTimeout=0 forces withTimeoutOrNull to return null.
        val first = gate.ensurePermission(66, { false }) {
            prompts.incrementAndGet()
            gate.onDeviceDetached(66)
        }
        assertFalse(first)
        delay(20.milliseconds)

        // Same deviceId replugged immediately (clock unchanged) must still reach dispatchPrompt
        // rather than being suppressed by a stale 60s timeout backoff.
        assertFalse(
            gate.ensurePermission(66, { false }) {
                prompts.incrementAndGet()
            },
        )
        assertEquals(2, prompts.get())
        gate.close()
    }

    @Test
    fun queuedDeviceDetachedWhileBlockedBehindAnotherPromptUnblocksImmediately() = runTest {
        val requestIds = CopyOnWriteArrayList<Pair<Int, Int>>()
        val gate = UsbPermissionGate(promptTimeout = 60.seconds)

        val dev1 = async {
            gate.ensurePermission(10, { false }) { reqId -> requestIds.add(10 to reqId) }
        }
        while (requestIds.isEmpty()) {
            delay(5.milliseconds)
        }
        val dev2 = async {
            gate.ensurePermission(20, { false }) { reqId -> requestIds.add(20 to reqId) }
        }
        delay(10.milliseconds)

        // Device 2 detaches while Device 1's 60s dialog is still open; dev2 must unblock now.
        gate.onDeviceDetached(20)
        assertFalse(withTimeout(1.seconds) { dev2.await() })

        // Replugging Device 2 starts a fresh prompt serialized behind Device 1.
        val dev2Replugged = async {
            gate.ensurePermission(20, { false }) { reqId -> requestIds.add(20 to reqId) }
        }
        gate.onPermissionResult(requestIds[0].second, granted = true)
        assertTrue(dev1.await())

        while (requestIds.size < 2) {
            delay(5.milliseconds)
        }
        assertEquals(20, requestIds[1].first)
        gate.onPermissionResult(requestIds[1].second, granted = true)
        assertTrue(dev2Replugged.await())
        gate.close()
    }
}
