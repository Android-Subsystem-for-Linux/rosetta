package com.github.asl.foundation

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.openSharedByteStreamPair
import com.github.asl.foundation.io.SharedReadableChannel
import com.github.asl.foundation.io.SharedWritableChannel
import com.github.asl.foundation.uds.UnixAddress
import com.github.asl.foundation.uds.UnixServerSocket
import com.github.asl.foundation.uds.UnixServerSocketFactory
import com.github.asl.foundation.uds.UnixSocket
import com.github.asl.foundation.uds.UnixSocketFactory
import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.ReadOnlyBufferException
import java.nio.channels.Channels
import java.nio.channels.ClosedByInterruptException
import java.nio.channels.ClosedChannelException
import java.nio.file.Files
import java.nio.file.Path
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.runInterruptible
import kotlinx.coroutines.withTimeout
import kotlinx.coroutines.withTimeoutOrNull
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * End-to-end host Linux JVM tests exercising Kotlin facades + UniFFI +
 * `libasl.foundation.jvm.so`.
 */
class FoundationNativeJvmTest {

    private interface Posix : Library {
        @Throws(LastErrorException::class)
        fun close(fd: Int): Int
    }

    private val posix: Posix = Native.load("c", Posix::class.java)

    private inner class RawFdPfd(private var rawFd: Int) : ParcelFileDescriptor(null) {
        override fun getFd(): Int {
            check(rawFd >= 0) { "RawFdPfd already closed or detached" }
            return rawFd
        }

        override fun detachFd(): Int {
            check(rawFd >= 0) { "RawFdPfd already closed or detached" }
            val out = rawFd
            rawFd = -1
            return out
        }

        override fun close() {
            val fd = rawFd
            if (fd >= 0) {
                rawFd = -1
                runCatching { posix.close(fd) }.onFailure {}
            }
        }
    }

    private fun openHostPair(
        capacity: Int = 4096,
        slotBytes: Int = 1024,
    ): Pair<SharedReadableChannel, SharedWritableChannel> {
        val pair = openSharedByteStreamPair(capacity.toUInt(), slotBytes.toUInt())
        val reader = SharedReadableChannel(
            RawFdPfd(pair.readerMemoryFd),
            RawFdPfd(pair.readerControlFd),
            pair.capacity.toInt(),
            pair.slotBytes.toInt(),
        )
        val writer = SharedWritableChannel(
            RawFdPfd(pair.writerMemoryFd),
            RawFdPfd(pair.writerControlFd),
            pair.capacity.toInt(),
            pair.slotBytes.toInt(),
        )
        return reader to writer
    }

    private fun countMemfdMappings(): Int = Files.readAllLines(Path.of("/proc/self/maps"))
        .count { it.contains("memfd:asl-byte-stream") }

    @Test
    fun sharedChannelDirectAndHeapBuffersWrapAndUnmapOnClose() {
        val beforeMaps = countMemfdMappings()
        val (reader, writer) = openHostPair(capacity = 4096, slotBytes = 1024)
        assertEquals(
            "Channels must stay unmapped before first I/O",
            beforeMaps,
            countMemfdMappings(),
        )

        val payload = ByteArray(1024 * 11 + 333) { index -> (index * 37 + 13).toByte() }
        val producerFailure = AtomicReference<Throwable?>()
        val producer = thread(isDaemon = true) {
            try {
                writer.use { out ->
                    var offset = 0
                    var useDirect = true
                    while (offset < payload.size) {
                        val step = minOf(777, payload.size - offset)
                        if (useDirect) {
                            // Exercise non-zero ByteBuffer position/limit slicing on direct buffers.
                            val direct = ByteBuffer.allocateDirect(step + 16)
                            val view: Buffer = direct
                            view.position(8)
                            direct.put(payload, offset, step)
                            view.position(8)
                            view.limit(8 + step)
                            assertEquals(step, out.write(direct))
                            assertFalse(direct.hasRemaining())
                        } else {
                            val heap = ByteBuffer.wrap(payload, offset, step)
                            assertEquals(step, out.write(heap))
                            assertFalse(heap.hasRemaining())
                        }
                        offset += step
                        useDirect = !useDirect
                    }
                }
            } catch (t: Throwable) {
                producerFailure.set(t)
            }
        }

        val received = ByteArrayOutputStream(payload.size)
        val directBuf = ByteBuffer.allocateDirect(512 + 12)
        val heapBuf = ByteBuffer.allocate(300)
        var useDirect = true
        var mappedObserved = false
        reader.use { input ->
            while (true) {
                val target = if (useDirect) {
                    val view: Buffer = directBuf
                    view.position(6)
                    view.limit(6 + 512)
                    directBuf
                } else {
                    val view: Buffer = heapBuf
                    view.clear()
                    heapBuf
                }
                val n = input.read(target)
                if (n < 0) break
                if (!mappedObserved && countMemfdMappings() > beforeMaps) {
                    mappedObserved = true
                }
                if (useDirect) {
                    val view: Buffer = directBuf
                    view.position(6)
                    view.limit(6 + n)
                    val chunk = ByteArray(n)
                    directBuf.get(chunk)
                    received.write(chunk)
                } else {
                    received.write(heapBuf.array(), 0, n)
                }
                useDirect = !useDirect
            }
        }

        producer.join(5_000)
        assertNull(producerFailure.get())
        assertTrue("Expected active memfd VMA while reading", mappedObserved)
        assertArrayEquals(payload, received.toByteArray())
        assertEquals(
            "close() must deterministically munmap both rings",
            beforeMaps,
            countMemfdMappings(),
        )
    }

    @Test
    fun sharedChannelWorksWithJdkChannelsInputAndOutputStreams() {
        val (reader, writer) = openHostPair(capacity = 4096, slotBytes = 1024)
        val payload = ByteArray(4096 * 3 + 77) { index -> (index * 17 + 3).toByte() }
        val failure = AtomicReference<Throwable?>()
        val producer = thread(isDaemon = true) {
            try {
                Channels.newOutputStream(writer).use { out ->
                    out.write(payload)
                }
            } catch (t: Throwable) {
                failure.set(t)
            }
        }
        val received = Channels.newInputStream(reader).use { it.readBytes() }
        producer.join(5_000)
        assertNull(failure.get())
        assertArrayEquals(payload, received)
    }

    @Test
    fun sharedChannelSurfacesTerminalErrorAndEnforcesContractChecks() {
        val (reader, writer) = openHostPair(capacity = 4096, slotBytes = 1024)
        reader.use { input ->
            writer.use { out ->
                assertThrows(ReadOnlyBufferException::class.java) {
                    input.read(ByteBuffer.allocateDirect(16).asReadOnlyBuffer())
                }
                out.write(ByteBuffer.wrap(ByteArray(500) { 0x5A }))
                out.finish("producer failure")
            }
            val collected = ByteArrayOutputStream()
            val error = assertThrows(IOException::class.java) {
                val buf = ByteBuffer.allocateDirect(256)
                val view: Buffer = buf
                while (true) {
                    view.clear()
                    val n = input.read(buf)
                    if (n < 0) break
                    view.flip()
                    val chunk = ByteArray(n)
                    buf.get(chunk)
                    collected.write(chunk)
                }
            }
            assertEquals(500, collected.size())
            assertEquals("producer failure", error.message)
        }
        assertThrows(ClosedChannelException::class.java) {
            reader.read(ByteBuffer.allocate(16))
        }
    }

    @Test
    fun sharedChannelRunInterruptibleCancelsBlockedReadAndWrite() = runBlocking {
        // Blocked read cancellation via AbstractInterruptibleChannel + eventfd wakeup.
        val (reader, writer) = openHostPair(capacity = 4096, slotBytes = 1024)
        try {
            val entered = CompletableDeferred<Unit>()
            val interrupted = AtomicReference<Throwable?>()
            val readerJob = launch(Dispatchers.IO) {
                try {
                    runInterruptible {
                        entered.complete(Unit)
                        reader.read(ByteBuffer.allocateDirect(64))
                    }
                } catch (e: ClosedByInterruptException) {
                    interrupted.set(e)
                    currentCoroutineContext().ensureActive()
                    throw e
                }
            }
            withTimeout(5.seconds) { entered.await() }
            delay(50.milliseconds)
            assertFalse(readerJob.isCompleted)
            readerJob.cancel()
            val finished = withTimeoutOrNull(2.seconds) {
                readerJob.join()
                true
            } ?: false
            assertTrue("Blocked SharedReadableChannel.read did not cancel", finished)
            assertTrue(readerJob.isCancelled)
            assertTrue(interrupted.get() is ClosedByInterruptException)
            assertFalse(reader.isOpen)
        } finally {
            reader.close()
            writer.close()
        }

        // Blocked write cancellation on full ring backpressure.
        val (reader2, writer2) = openHostPair(capacity = 2048, slotBytes = 1024)
        try {
            val entered = CompletableDeferred<Unit>()
            val interrupted = AtomicReference<Throwable?>()
            val writerJob = launch(Dispatchers.IO) {
                try {
                    runInterruptible {
                        entered.complete(Unit)
                        writer2.write(ByteBuffer.allocateDirect(4096))
                    }
                } catch (e: ClosedByInterruptException) {
                    interrupted.set(e)
                    currentCoroutineContext().ensureActive()
                    throw e
                }
            }
            withTimeout(5.seconds) { entered.await() }
            delay(50.milliseconds)
            assertFalse(writerJob.isCompleted)
            writerJob.cancel()
            val finished = withTimeoutOrNull(2.seconds) {
                writerJob.join()
                true
            } ?: false
            assertTrue("Blocked SharedWritableChannel.write did not cancel", finished)
            assertTrue(writerJob.isCancelled)
            assertTrue(interrupted.get() is ClosedByInterruptException)
            assertFalse(writer2.isOpen)
        } finally {
            writer2.close()
            reader2.close()
        }
    }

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

    @Test
    fun sharedWritableChannelConcurrentFinishAndCloseIsIdempotent() {
        val unexpected = AtomicReference<Throwable?>()
        repeat(24) {
            val (reader, writer) = openHostPair(capacity = 4096, slotBytes = 1024)
            val start = CountDownLatch(1)
            val finisher = thread(isDaemon = true) {
                start.await()
                try {
                    writer.finish("raced error")
                } catch (_: IOException) {
                    // Expected if close() won the race.
                } catch (t: Throwable) {
                    unexpected.compareAndSet(null, t)
                }
            }
            val closer = thread(isDaemon = true) {
                start.await()
                try {
                    writer.close()
                    writer.close()
                } catch (t: Throwable) {
                    unexpected.compareAndSet(null, t)
                }
            }
            start.countDown()
            finisher.join(2_000)
            closer.join(2_000)
            reader.close()
            assertNull(
                "Unexpected error during concurrent SharedWritableChannel finish/close",
                unexpected.get(),
            )
        }
    }
}
