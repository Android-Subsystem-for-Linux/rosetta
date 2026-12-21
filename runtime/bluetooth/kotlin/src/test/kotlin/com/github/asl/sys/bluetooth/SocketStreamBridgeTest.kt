package com.github.asl.sys.bluetooth

import com.github.asl.sys.bluetooth.bindings.NativeStreamHandleInterface
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class SocketStreamBridgeTest {
    private class FakeNativeStream : NativeStreamHandleInterface {
        val closed = AtomicBoolean(false)

        override suspend fun recv(): ByteArray? = null

        override suspend fun send(data: ByteArray): Boolean = false

        override fun closeStream() {
            closed.set(true)
        }
    }

    private class BlockingClientChannel(
        private val connectEntered: CountDownLatch,
        private val releaseConnect: CountDownLatch,
        private val failOnClose: Boolean = true,
    ) : SocketStreamBridge.StreamChannel {
        val closed = AtomicBoolean(false)
        val closedLatch = CountDownLatch(1)

        override val peerAddress: String = "AA:BB:CC:DD:EE:01"
        override val peerAddressType: UByte = AdapterMonitor.ADDR_TYPE_BREDR
        override val maxReceivePacketSize: Int = 512
        override val inputStream: InputStream = ByteArrayInputStream(ByteArray(0))
        override val outputStream: OutputStream = ByteArrayOutputStream()

        override fun connect() {
            connectEntered.countDown()
            releaseConnect.await(5, TimeUnit.SECONDS)
            if (failOnClose && closed.get()) {
                throw IOException("socket closed during connect")
            }
        }

        override fun close() {
            closed.set(true)
            closedLatch.countDown()
            releaseConnect.countDown()
        }
    }

    private class ControlledServerChannel(
        private val acceptEntered: CountDownLatch,
        private val allowAcceptReturn: CountDownLatch,
        private val acceptedChannel: BlockingClientChannel,
    ) : SocketStreamBridge.ServerChannel {
        val closed = AtomicBoolean(false)
        private val delivered = AtomicBoolean(false)

        override val psm: Int = 0x0081

        override fun accept(): SocketStreamBridge.StreamChannel {
            if (delivered.compareAndSet(false, true)) {
                acceptEntered.countDown()
                allowAcceptReturn.await(5, TimeUnit.SECONDS)
                return acceptedChannel
            }
            throw IOException("listener closed")
        }

        override fun close() {
            closed.set(true)
        }
    }

    @Test
    fun releaseSessionDuringBlockingConnectClosesSocketWithoutLeak() = runTest {
        val connectEntered = CountDownLatch(1)
        val releaseConnect = CountDownLatch(1)
        val channel = BlockingClientChannel(connectEntered, releaseConnect, failOnClose = false)
        val bridge = SocketStreamBridge(
            object : SocketStreamBridge.Transport {
                override fun createClientChannel(
                    transport: UByte,
                    address: String,
                    uuid: String,
                    psm: UInt,
                    secure: Boolean,
                ): SocketStreamBridge.StreamChannel = channel

                override fun openServerChannel(
                    transport: UByte,
                    uuid: String,
                    serviceName: String,
                    secure: Boolean,
                ): SocketStreamBridge.ServerChannel = error("unused")
            },
        )
        val stream = FakeNativeStream()
        val openDeferred = async(Dispatchers.Default) {
            runCatching {
                bridge.openStream(
                    sessionId = "s-1",
                    transport = 0u,
                    address = "AA:BB:CC:DD:EE:01",
                    uuid = "",
                    psm = 0u,
                    secure = false,
                    stream = stream,
                    scope = this,
                )
            }
        }

        assertTrue(connectEntered.await(5, TimeUnit.SECONDS))
        // Session disconnects while connect() is blocking; socket must be closed immediately and
        // never leaked even if connect() returns without throwing IOException.
        bridge.releaseSession("s-1")

        val outcome = openDeferred.await()
        assertTrue("openStream must fail after session release", outcome.isFailure)
        assertTrue("socket must be closed on release race", channel.closed.get())
        assertTrue("native stream must be closed on release race", stream.closed.get())
        assertEquals(0, bridge.activeSocketCount())
    }

    @Test
    fun releaseSessionRacingWithAcceptClosesAcceptedSocketAndEnforcesListenerOwnership() = runTest {
        val acceptEntered = CountDownLatch(1)
        val allowAcceptReturn = CountDownLatch(1)
        val acceptedChannel = BlockingClientChannel(CountDownLatch(0), CountDownLatch(0))
        val serverChannel = ControlledServerChannel(
            acceptEntered = acceptEntered,
            allowAcceptReturn = allowAcceptReturn,
            acceptedChannel = acceptedChannel,
        )
        val bridge = SocketStreamBridge(
            object : SocketStreamBridge.Transport {
                override fun createClientChannel(
                    transport: UByte,
                    address: String,
                    uuid: String,
                    psm: UInt,
                    secure: Boolean,
                ): SocketStreamBridge.StreamChannel = error("unused")

                override fun openServerChannel(
                    transport: UByte,
                    uuid: String,
                    serviceName: String,
                    secure: Boolean,
                ): SocketStreamBridge.ServerChannel = serverChannel
            },
        )

        val incomingSeen = CompletableDeferred<ULong>()
        bridge.listenStream(
            sessionId = "s-owner",
            listenerId = 7uL,
            transport = 1u,
            uuid = "",
            serviceName = "svc",
            secure = false,
            scope = this,
        ) { _, incomingId, _, _, _ ->
            incomingSeen.complete(incomingId)
        }

        assertTrue(acceptEntered.await(5, TimeUnit.SECONDS))

        // Non-owner closeListener must be ignored.
        bridge.closeListener("s-other", 7uL)
        assertFalse(serverChannel.closed.get())
        assertEquals(1, bridge.activeListenerCount())

        // Release owner session BEFORE accept() finishes returning the newly accepted socket.
        bridge.releaseSession("s-owner")
        assertTrue(serverChannel.closed.get())
        assertEquals(0, bridge.activeListenerCount())

        // Let accept() return the socket after releaseSession() already ran: bridge must close it
        // immediately instead of leaking it in pendingAccepted.
        allowAcceptReturn.countDown()
        assertTrue(
            "accepted socket after release must be closed",
            acceptedChannel.closedLatch.await(5, TimeUnit.SECONDS),
        )
        assertEquals(0, bridge.pendingSocketCount())
        assertFalse("onIncoming must not fire for released session", incomingSeen.isCompleted)
    }
}
