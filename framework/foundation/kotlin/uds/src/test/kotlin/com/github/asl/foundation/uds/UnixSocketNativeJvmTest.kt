package com.github.asl.foundation.uds

import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.file.Files
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * End-to-end host Linux JVM tests exercising [UnixSocket]/[UnixServerSocket] + UniFFI +
 * `libasl.foundation.jni.so`.
 */
class UnixSocketNativeJvmTest {

    @Test
    fun unixSocketEndToEndOptionsTimeoutsAndCloseWakeup() {
        val address = UnixAddress.ofAbstract("asl.uds.jvm.${System.nanoTime()}")
        UnixServerSocket.newInstance().use { server ->
            server.bind(address, 16)
            server.soTimeout = 60
            assertThrows(SocketTimeoutException::class.java) {
                server.accept().close()
            }

            server.soTimeout = 2_000
            val accepted = AtomicReference<UnixSocket?>()
            val acceptError = AtomicReference<Throwable?>()
            val acceptThread = thread(isDaemon = true) {
                try {
                    accepted.set(server.accept() as UnixSocket)
                } catch (t: Throwable) {
                    acceptError.set(t)
                }
            }

            UnixSocketFactory(address).createSocket().use { raw ->
                val client = raw as UnixSocket
                client.setSoLinger(true, 2)
                client.connect(address, 2_000)
                acceptThread.join(2_000)
                assertNull(acceptError.get())
                val peer = requireNotNull(accepted.get())
                peer.use {
                    assertEquals(2, client.soLinger)
                    client.setSoLinger(false, 0)
                    assertEquals(-1, client.soLinger)
                    assertTrue(peer.peerCredentials().pid > 0)

                    val payload = ByteArray(512) { index -> index.toByte() }
                    assertEquals(0, client.pendingOutputBytes())
                    client.getOutputStream().write(payload)
                    assertTrue(client.pendingOutputBytes() >= payload.size)
                    assertTrue(peer.getInputStream().available() >= payload.size)

                    val drained = ByteArray(payload.size)
                    var read = 0
                    while (read < drained.size) {
                        val n = peer.getInputStream().read(drained, read, drained.size - read)
                        assertTrue(n > 0)
                        read += n
                    }
                    assertArrayEquals(payload, drained)
                    assertEquals(0, client.pendingOutputBytes())

                    peer.soTimeout = 60
                    assertThrows(SocketTimeoutException::class.java) {
                        peer.getInputStream().read()
                    }
                    client.shutdownOutput()
                    assertEquals(-1, peer.getInputStream().read())
                }
            }

            // Closing listener unblocks concurrent accept().
            server.soTimeout = 0
            val done = CountDownLatch(1)
            val unexpected = AtomicReference<Throwable?>()
            val waiter = thread(isDaemon = true) {
                try {
                    server.accept()
                    unexpected.set(AssertionError("accept unexpectedly returned after close"))
                } catch (_: SocketException) {
                    // Expected on close().
                } catch (t: Throwable) {
                    unexpected.set(t)
                } finally {
                    done.countDown()
                }
            }
            Thread.sleep(40)
            server.close()
            assertTrue("close() did not unblock accept()", done.await(2, TimeUnit.SECONDS))
            waiter.join(500)
            assertNull(unexpected.get())
        }
    }

    @Test
    fun unixSocketUnconnectedValidationAndFilesystemSocket() {
        val socket = UnixSocket.newInstance()
        assertEquals(-1, socket.soLinger)
        socket.setSoLinger(true, 3)
        assertEquals(3, socket.soLinger)
        socket.setSoLinger(false, -1)
        assertEquals(-1, socket.soLinger)
        assertThrows(IllegalArgumentException::class.java) { socket.setSoLinger(true, -1) }
        assertThrows(SocketException::class.java) { socket.pendingOutputBytes() }
        socket.close()
        assertThrows(SocketException::class.java) { socket.setSoLinger(true, 1) }

        val dir = Files.createTempDirectory("asl-uds-fs-jvm-")
        try {
            val fsAddr = UnixAddress.ofFile(dir.resolve("docker.sock").toFile())
            UnixServerSocketFactory().createServerSocket().use { server ->
                server.bind(fsAddr)
                val accepted = AtomicReference<UnixSocket?>()
                val t = thread(isDaemon = true) { accepted.set(server.accept() as UnixSocket) }
                UnixSocket.connectTo(fsAddr, 2_000).use { client ->
                    t.join(2_000)
                    requireNotNull(accepted.get()).use { peer ->
                        client.getOutputStream().write("ok".toByteArray())
                        val buf = ByteArray(2)
                        assertEquals(2, peer.getInputStream().read(buf))
                        assertEquals("ok", String(buf))
                    }
                }
            }
        } finally {
            Files.walk(dir).sorted(Comparator.reverseOrder()).forEach { Files.deleteIfExists(it) }
        }
    }

    @Test
    fun unixSocketConcurrentCloseNeverThrowsIllegalStateException() {
        val unexpected = AtomicReference<Throwable?>()
        repeat(24) {
            val socket = UnixSocket.newInstance()
            val start = CountDownLatch(1)
            val closer = thread(isDaemon = true) {
                start.await()
                try {
                    socket.close()
                    socket.close()
                } catch (t: Throwable) {
                    unexpected.compareAndSet(null, t)
                }
            }
            val worker = thread(isDaemon = true) {
                start.await()
                try {
                    socket.setSoLinger(true, 1)
                    socket.soLinger
                    socket.takeReceivedFileDescriptors()
                    socket.pendingOutputBytes()
                } catch (_: SocketException) {
                    // Expected when racing with close().
                } catch (t: Throwable) {
                    unexpected.compareAndSet(null, t)
                }
            }
            start.countDown()
            closer.join(2_000)
            worker.join(2_000)
            assertNull("Unexpected error during concurrent UnixSocket.close()", unexpected.get())
        }
    }
}
