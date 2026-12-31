package com.github.asl.sys.sentry.usb

import com.github.asl.process.ForegroundLease
import com.github.asl.sys.sentry.gobind.proxy.USBDeviceSnapshot
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class UsbHostSessionTest {
    @Test
    fun levelTriggeredFgsLeaseAcquiresOnceAndReleasesAtZero() = runBlocking {
        val acquires = AtomicInteger(0)
        val releases = AtomicInteger(0)
        val releaseSignal = CompletableDeferred<Unit>()

        val tracker = UsbFgsLeaseTracker(
            parentScope = this,
            acquireLease = {
                acquires.incrementAndGet()
                object : ForegroundLease {
                    override suspend fun release() {
                        releases.incrementAndGet()
                        releaseSignal.complete(Unit)
                    }
                }
            },
        )

        assertTrue(tracker.onFdOpened())
        assertTrue(tracker.onFdOpened())
        assertEquals(1, acquires.get())
        assertEquals(0, releases.get())

        tracker.onFdClosed()
        assertEquals(0, releases.get())

        tracker.onFdClosed()
        releaseSignal.await()
        assertEquals(1, releases.get())
        tracker.close()
    }

    @Test
    fun cancellationDuringFgsAcquireRollsBackCountAndReleasesLateLease() = runBlocking {
        val fgsEntered = CompletableDeferred<Unit>()
        val gate = CompletableDeferred<Unit>()
        val releases = AtomicInteger(0)

        val tracker = UsbFgsLeaseTracker(
            parentScope = this,
            acquireLease = {
                fgsEntered.complete(Unit)
                gate.await()
                object : ForegroundLease {
                    override suspend fun release() {
                        releases.incrementAndGet()
                    }
                }
            },
        )

        val job = async { tracker.onFdOpened() }
        fgsEntered.await()
        job.cancel()
        val _ = runCatching { job.await() }
        // Re-opening after rollback must cleanly acquire a new lease (count returned to 0).
        gate.complete(Unit)
        assertTrue(tracker.onFdOpened())
        tracker.close()
        assertEquals(1, releases.get())
    }

    @Test
    fun concurrentCloseDuringOpenReturnsFalseAndReleasesAcquiredLease() = runBlocking {
        val fgsEntered = CompletableDeferred<Unit>()
        val closeGate = CompletableDeferred<Unit>()
        val releases = AtomicInteger(0)

        val tracker = UsbFgsLeaseTracker(
            parentScope = this,
            acquireLease = {
                fgsEntered.complete(Unit)
                closeGate.await()
                object : ForegroundLease {
                    override suspend fun release() {
                        releases.incrementAndGet()
                    }
                }
            },
        )

        val openJob = async { tracker.onFdOpened() }
        fgsEntered.await()
        val closeJob = async { tracker.close() }
        closeGate.complete(Unit)

        assertFalse(openJob.await())
        closeJob.await()
        assertTrue(tracker.isClosed)
        assertEquals(1, releases.get())
        assertFalse(tracker.onFdOpened())
    }

    @Test
    fun revokedFgsLeaseTriggersReacquireOnNextOpen() = runBlocking {
        val acquires = AtomicInteger(0)
        var revokeFirst: (() -> Unit)? = null
        val tracker = UsbFgsLeaseTracker(
            parentScope = this,
            acquireLease = { onRevoked ->
                if (acquires.incrementAndGet() == 1) {
                    revokeFirst = onRevoked
                }
                object : ForegroundLease {
                    override suspend fun release() = Unit
                }
            },
        )

        assertTrue(tracker.onFdOpened())
        assertEquals(1, acquires.get())
        revokeFirst?.invoke()
        // Allow async revocation cleanup on trackerScope to settle before second open.
        kotlinx.coroutines.yield()
        assertTrue(tracker.onFdOpened())
        assertEquals(2, acquires.get())
        tracker.close()
    }

    @Test
    fun bufferedPreStartEventsDeliverInOrderAndBeginShutdownRunsOnce() = runBlocking {
        val queue = UsbHotplugQueue()
        val shutdownCalls = AtomicInteger(0)
        val received = CopyOnWriteArrayList<String>()
        val allDelivered = CompletableDeferred<Unit>()

        val snap = USBDeviceSnapshot(
            deviceID = 5u,
            busNum = 1u,
            devNum = 2u,
            vendorID = 0x0483u,
            productID = 0x3748u,
            bcdUSB = 0x0200u,
            deviceClass = 0u,
            deviceSubclass = 0u,
            deviceProtocol = 0u,
            hasPermission = false,
            manufacturer = "",
            product = "",
            serial = "",
            configs = emptyList(),
        )
        assertTrue(queue.enqueueAttached(snap))
        assertTrue(queue.enqueueDetached(5L))

        queue.startObserving(
            scope = this,
            dispatcher = Dispatchers.Unconfined,
            onAttached = { received.add("attach:${it.deviceID}") },
            onDetached = {
                received.add("detach:$it")
                allDelivered.complete(Unit)
            },
        )
        allDelivered.await()
        assertEquals(listOf("attach:5", "detach:5"), received)

        queue.beginShutdown { shutdownCalls.incrementAndGet() }
        queue.close { shutdownCalls.incrementAndGet() }
        assertEquals(1, shutdownCalls.get())
        assertFalse(queue.enqueueDetached(6L))
    }
}
