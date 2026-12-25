package com.github.asl.sys.usb

import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UsbPermissionCoordinatorTest {
    @Test
    fun singleFlightCoalescesConcurrentRequestsAndSuppressesAfterExplicitDenyUntilDetach() =
        runTest {
            val prompts = AtomicInteger(0)
            val requestIds = CopyOnWriteArrayList<Int>()
            val coord = UsbPermissionCoordinator(
                hasPermissionFn = { false },
                dispatchPrompt = { _, _ -> },
                unregisterReceiverFn = {},
                promptTimeout = 500.milliseconds,
                timeoutBackoff = 200.milliseconds,
            )
            val dispatch: (Int) -> Unit = { reqId ->
                prompts.incrementAndGet()
                requestIds.add(reqId)
            }

            val first = async { coord.ensurePermissionById(42, { false }, dispatch) }
            val second = async { coord.ensurePermissionById(42, { false }, dispatch) }
            while (requestIds.isEmpty()) {
                delay(5.milliseconds)
            }
            assertEquals(1, prompts.get())
            coord.onPermissionResult(requestIds[0], granted = false)
            assertFalse(first.await())
            assertFalse(second.await())

            // Explicit denial suppresses repeated prompts for the same deviceId attachment.
            assertFalse(coord.ensurePermissionById(42, { false }, dispatch))
            assertEquals(1, prompts.get())

            // Detach resets suppression so a replugged device can prompt again.
            coord.onDeviceDetached(42)
            val third = async { coord.ensurePermissionById(42, { false }, dispatch) }
            while (requestIds.size < 2) {
                delay(5.milliseconds)
            }
            assertEquals(2, prompts.get())
            assertTrue(requestIds[1] > requestIds[0])
            coord.onPermissionResult(requestIds[1], granted = true)
            assertTrue(third.await())
            coord.close()
        }

    @Test
    fun timeoutAppliesShortBackoffThenAllowsRetry() = runTest {
        val prompts = AtomicInteger(0)
        val clock = AtomicLong(1_000L)
        val requestIds = CopyOnWriteArrayList<Int>()
        val coord = UsbPermissionCoordinator(
            hasPermissionFn = { false },
            dispatchPrompt = { _, _ -> },
            unregisterReceiverFn = {},
            nowMs = { clock.get() },
            promptTimeout = 20.milliseconds,
            timeoutBackoff = 500.milliseconds,
        )
        val dispatch: (Int) -> Unit = { reqId ->
            prompts.incrementAndGet()
            requestIds.add(reqId)
        }

        assertFalse(coord.ensurePermissionById(7, { false }, dispatch))
        assertEquals(1, prompts.get())

        // Within backoff window, no new prompt is dispatched.
        clock.addAndGet(100L)
        assertFalse(coord.ensurePermissionById(7, { false }, dispatch))
        assertEquals(1, prompts.get())

        // After backoff expires, a retry is allowed.
        clock.addAndGet(500L)
        val retry = async { coord.ensurePermissionById(7, { false }, dispatch) }
        while (requestIds.size < 2) {
            delay(5.milliseconds)
        }
        coord.onPermissionResult(requestIds[1], granted = true)
        assertTrue(retry.await())
        assertEquals(2, prompts.get())
        coord.close()
    }

    @Test
    fun detachUnblocksPromptMutexImmediatelyWithoutPoisoningState() = runTest {
        val requestIds = CopyOnWriteArrayList<Pair<Int, Int>>()
        val coord = UsbPermissionCoordinator(
            hasPermissionFn = { false },
            dispatchPrompt = { _, _ -> },
            unregisterReceiverFn = {},
            promptTimeout = 60_000.milliseconds,
            timeoutBackoff = 10_000.milliseconds,
        )

        val dev1 = async {
            coord.ensurePermissionById(10, { false }) { reqId -> requestIds.add(10 to reqId) }
        }
        while (requestIds.isEmpty()) {
            delay(5.milliseconds)
        }
        val dev2 = async {
            coord.ensurePermissionById(20, { false }) { reqId -> requestIds.add(20 to reqId) }
        }

        // Detaching device 10 must wake promptMutex immediately so device 20 prompts without 60 s wait.
        coord.onDeviceDetached(10)
        assertFalse(dev1.await())

        while (requestIds.size < 2) {
            delay(5.milliseconds)
        }
        assertEquals(20, requestIds[1].first)
        coord.onPermissionResult(requestIds[1].second, granted = true)
        assertTrue(dev2.await())

        // Device 10 must not be marked explicitlyDenied or in timeout backoff after detach.
        val dev1Replugged = async {
            coord.ensurePermissionById(10, { false }) { reqId -> requestIds.add(10 to reqId) }
        }
        while (requestIds.size < 3) {
            delay(5.milliseconds)
        }
        coord.onPermissionResult(requestIds[2].second, granted = true)
        assertTrue(dev1Replugged.await())
        coord.close()
    }

    @Test
    fun cancellingFirstCallerDoesNotCancelCoalescedWaiter() = runTest {
        val requestIds = CopyOnWriteArrayList<Int>()
        val coord = UsbPermissionCoordinator(
            hasPermissionFn = { false },
            dispatchPrompt = { _, _ -> },
            unregisterReceiverFn = {},
            promptTimeout = 5_000.milliseconds,
        )
        val dispatch: (Int) -> Unit = { reqId -> requestIds.add(reqId) }

        val first = async { coord.ensurePermissionById(99, { false }, dispatch) }
        while (requestIds.isEmpty()) {
            delay(5.milliseconds)
        }
        val second = async { coord.ensurePermissionById(99, { false }, dispatch) }
        delay(10.milliseconds)

        first.cancel()
        coord.onPermissionResult(requestIds[0], granted = true)
        assertTrue(second.await())
        coord.close()
    }
}
