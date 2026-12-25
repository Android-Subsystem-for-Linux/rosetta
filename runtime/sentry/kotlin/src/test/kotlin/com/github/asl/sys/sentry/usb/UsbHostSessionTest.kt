package com.github.asl.sys.sentry.usb

import android.system.OsConstants
import com.github.asl.process.ForegroundLease
import com.github.asl.sys.sentry.gobind.proxy.USBDeviceSnapshot
import java.io.IOException
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.channels.Channel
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
        val events = Channel<UsbHostSession.HotplugEvent>(Channel.UNLIMITED)
        val nextFd = AtomicInteger(100)

        val session = UsbHostSession(
            initialDevices = emptyList(),
            parentScope = this,
            events = events,
            ioDispatcher = Dispatchers.Unconfined,
            acquireFgsLease = {
                acquires.incrementAndGet()
                object : ForegroundLease {
                    override suspend fun release() {
                        releases.incrementAndGet()
                        releaseSignal.complete(Unit)
                    }
                }
            },
            opener = { _, _ ->
                val fd = nextFd.incrementAndGet()
                UsbHostSession.OpenedDevice.Ready(
                    dup = AutoCloseable {},
                    detachFd = { fd },
                    serial = "SN-$fd",
                    rawDescriptors = byteArrayOf(0x12, 0x01),
                )
            },
            shutdownInputs = {},
        )

        val r1 = session.openDevice(1L, true)
        val r2 = session.openDevice(2L, true)
        assertEquals(0L, r1.errno)
        assertEquals(0L, r2.errno)
        assertEquals(1, acquires.get())
        assertEquals(0, releases.get())

        session.releaseLease()
        assertEquals(0, releases.get())

        session.releaseLease()
        releaseSignal.await()
        assertEquals(1, releases.get())
        session.close()
    }

    @Test
    fun cancellationDuringFgsAcquireClosesDupAndRollsBackCount() = runBlocking {
        val dupClosed = AtomicBoolean(false)
        val fgsEntered = CompletableDeferred<Unit>()
        val gate = CompletableDeferred<Unit>()
        val events = Channel<UsbHostSession.HotplugEvent>(Channel.UNLIMITED)

        val session = UsbHostSession(
            initialDevices = emptyList(),
            parentScope = this,
            events = events,
            ioDispatcher = Dispatchers.Unconfined,
            acquireFgsLease = {
                fgsEntered.complete(Unit)
                gate.await()
                object : ForegroundLease {
                    override suspend fun release() = Unit
                }
            },
            opener = { _, _ ->
                UsbHostSession.OpenedDevice.Ready(
                    dup = AutoCloseable { dupClosed.set(true) },
                    detachFd = { 77 },
                    serial = "SN",
                    rawDescriptors = ByteArray(0),
                )
            },
            shutdownInputs = {},
        )

        val job = async { session.openDevice(1L, true) }
        fgsEntered.await()
        job.cancel()
        val _ = runCatching { job.await() }
        assertTrue("un-detached dup must be closed on cancel", dupClosed.get())
        session.close()
    }

    @Test
    fun ioExceptionAndConcurrentCloseReturnErrorWithoutLeakingDup() = runBlocking {
        val dupClosed = AtomicBoolean(false)
        val closeGate = CompletableDeferred<Unit>()
        val fgsEntered = CompletableDeferred<Unit>()
        val events = Channel<UsbHostSession.HotplugEvent>(Channel.UNLIMITED)
        val shouldThrowIo = AtomicBoolean(true)

        val session = UsbHostSession(
            initialDevices = emptyList(),
            parentScope = this,
            events = events,
            ioDispatcher = Dispatchers.Unconfined,
            acquireFgsLease = {
                fgsEntered.complete(Unit)
                closeGate.await()
                object : ForegroundLease {
                    override suspend fun release() = Unit
                }
            },
            opener = { _, _ ->
                if (shouldThrowIo.get()) {
                    throw IOException("EBADF")
                }
                UsbHostSession.OpenedDevice.Ready(
                    dup = AutoCloseable { dupClosed.set(true) },
                    detachFd = { 88 },
                    serial = "",
                    rawDescriptors = ByteArray(0),
                )
            },
            shutdownInputs = {},
        )

        val ioErr = session.openDevice(1L, true)
        assertEquals(-1L, ioErr.fd)
        assertEquals(OsConstants.EIO.toLong(), ioErr.errno)

        shouldThrowIo.set(false)
        val openJob = async { session.openDevice(2L, true) }
        fgsEntered.await()
        val closeJob = async { session.close() }
        closeGate.complete(Unit)
        val res = openJob.await()
        closeJob.await()
        assertEquals(-1L, res.fd)
        assertEquals(OsConstants.ENODEV.toLong(), res.errno)
        assertTrue("dup must be closed when session closes mid-open", dupClosed.get())
    }

    @Test
    fun bufferedPreStartEventsDeliverInOrderAndBeginShutdownRunsOnce() = runBlocking {
        val events = Channel<UsbHostSession.HotplugEvent>(Channel.UNLIMITED)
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
        events.trySend(UsbHostSession.HotplugEvent.Attached(snap))
        events.trySend(UsbHostSession.HotplugEvent.Detached(5L))

        val session = UsbHostSession(
            initialDevices = listOf(snap),
            parentScope = this,
            events = events,
            ioDispatcher = Dispatchers.Unconfined,
            acquireFgsLease = { null },
            opener = { _, _ -> UsbHostSession.OpenedDevice.Failed(OsConstants.ENODEV) },
            shutdownInputs = { shutdownCalls.incrementAndGet() },
        )

        session.startObserving(
            scope = this,
            onAttached = { received.add("attach:${it.deviceID}") },
            onDetached = {
                received.add("detach:$it")
                allDelivered.complete(Unit)
            },
        )
        allDelivered.await()
        assertEquals(listOf("attach:5", "detach:5"), received)

        session.beginShutdown()
        session.close()
        assertEquals(1, shutdownCalls.get())
        assertFalse(events.trySend(UsbHostSession.HotplugEvent.Detached(6L)).isSuccess)
    }
}
