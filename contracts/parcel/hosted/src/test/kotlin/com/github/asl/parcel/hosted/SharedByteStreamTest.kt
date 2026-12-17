package com.github.asl.parcel.hosted

import android.os.ParcelFileDescriptor
import com.github.asl.proto.hosted.StreamControl
import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.ByteArrayOutputStream
import java.io.FileDescriptor
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.StandardOpenOption
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.concurrent.thread
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class SharedByteStreamTest {
    private interface Posix : Library {
        @Throws(LastErrorException::class)
        fun open(pathname: String, flags: Int): Int

        @Throws(LastErrorException::class)
        fun close(fd: Int): Int

        @Throws(LastErrorException::class)
        fun mkfifo(pathname: String, mode: Int): Int
    }

    private val posix: Posix = Native.load("c", Posix::class.java)

    private class MemoryPfd(private val rawFd: Int, private val closeFd: (Int) -> Unit) :
        ParcelFileDescriptor(null) {
        private var closed = false

        override fun getFd(): Int {
            check(!closed) { "MemoryPfd is closed" }
            return rawFd
        }

        override fun close() {
            if (!closed) {
                closed = true
                closeFd(rawFd)
            }
        }
    }

    private class ControlPfd(
        private val readStream: FileInputStream,
        private val writeStream: FileOutputStream,
    ) : ParcelFileDescriptor(null) {
        private val fdCalls = AtomicInteger(0)

        override fun getFileDescriptor(): FileDescriptor = if (fdCalls.getAndIncrement() == 0) {
            readStream.fd
        } else {
            writeStream.fd
        }

        override fun close() {
            runCatching { readStream.close() }.onFailure {}
            runCatching { writeStream.close() }.onFailure {}
        }
    }

    private class StreamHarness(
        val dir: Path,
        val memPath: Path,
        val stream: SharedByteStream,
        val memChannel: FileChannel,
        val producerOut: FileOutputStream,
        val producerIn: FileInputStream,
        val capacity: Int,
        val slotBytes: Int,
    ) : AutoCloseable {
        override fun close() {
            runCatching { stream.close() }.onFailure {}
            runCatching { producerOut.close() }.onFailure {}
            runCatching { producerIn.close() }.onFailure {}
            runCatching { memChannel.close() }.onFailure {}
            Files.walk(dir).sorted(Comparator.reverseOrder()).forEach { Files.deleteIfExists(it) }
        }
    }

    private fun openFifoPair(fifo: Path): Pair<FileInputStream, FileOutputStream> {
        assertEquals(0, posix.mkfifo(fifo.toString(), FIFO_MODE))
        val keeper = posix.open(fifo.toString(), O_RDWR)
        return try {
            val reader = FileInputStream(fifo.toFile())
            val writer = FileOutputStream(fifo.toFile())
            reader to writer
        } finally {
            posix.close(keeper)
        }
    }

    private fun createHarness(capacity: Int = 4096, slotBytes: Int = 1024): StreamHarness {
        val dir = Files.createTempDirectory("asl-shared-stream-")
        val memPath = dir.resolve("ring.bin")
        val memChannel = FileChannel.open(
            memPath,
            StandardOpenOption.CREATE_NEW,
            StandardOpenOption.READ,
            StandardOpenOption.WRITE,
        )
        memChannel.write(ByteBuffer.allocate(capacity), 0L)
        val memFd = posix.open(memPath.toString(), O_RDONLY)
        val (consumerIn, producerOut) = openFifoPair(dir.resolve("p2c.fifo"))
        val (producerIn, consumerOut) = openFifoPair(dir.resolve("c2p.fifo"))
        val stream = SharedByteStream(
            memory = MemoryPfd(memFd) { fd -> posix.close(fd) },
            control = ControlPfd(consumerIn, consumerOut),
            capacity = capacity,
            slotBytes = slotBytes,
        )
        return StreamHarness(
            dir = dir,
            memPath = memPath,
            stream = stream,
            memChannel = memChannel,
            producerOut = producerOut,
            producerIn = producerIn,
            capacity = capacity,
            slotBytes = slotBytes,
        )
    }

    private fun isMappedInProcSelfMaps(path: Path): Boolean =
        Files.readString(Path.of("/proc/self/maps")).contains(path.toAbsolutePath().toString())

    private fun startProducer(
        harness: StreamHarness,
        payload: ByteArray,
        terminalError: String = "",
    ): Pair<Thread, AtomicReference<Throwable?>> {
        val failure = AtomicReference<Throwable?>()
        val worker = thread(isDaemon = true) {
            try {
                val slotCount = harness.capacity / harness.slotBytes
                var offset = 0
                var slotOffset = 0
                var pending = 0
                while (offset < payload.size) {
                    if (pending == slotCount) {
                        val ack = StreamControl.parseDelimitedFrom(harness.producerIn)
                        check(ack != null && ack.hasConsumed()) { "Expected CONSUMED frame" }
                        pending--
                    }
                    val chunk = minOf(harness.slotBytes, payload.size - offset)
                    val written = harness.memChannel.write(
                        ByteBuffer.wrap(payload, offset, chunk),
                        slotOffset.toLong(),
                    )
                    check(written == chunk) { "Short ring write: $written != $chunk" }
                    StreamControl.newBuilder().setReadyBytes(chunk).build()
                        .writeDelimitedTo(harness.producerOut)
                    harness.producerOut.flush()
                    offset += chunk
                    slotOffset = (slotOffset + harness.slotBytes) % harness.capacity
                    pending++
                }
                StreamControl.newBuilder().setFinished(terminalError).build()
                    .writeDelimitedTo(harness.producerOut)
                harness.producerOut.flush()
                while (pending > 0) {
                    val ack = StreamControl.parseDelimitedFrom(harness.producerIn)
                    if (ack == null || !ack.hasConsumed()) break
                    pending--
                }
            } catch (t: Throwable) {
                failure.set(t)
            }
        }
        return worker to failure
    }

    @Test
    fun mmapReadsAcrossMultipleRingWrapsAndUnmapsOnClose() = runBlocking {
        val payload = ByteArray(1024 * 11 + 333) { index -> (index * 37 + 13).toByte() }
        createHarness(capacity = 4096, slotBytes = 1024).use { harness ->
            assertFalse(
                "Stream should not mmap before first read",
                isMappedInProcSelfMaps(harness.memPath),
            )
            val (producer, producerFailure) = startProducer(harness, payload)

            val received = ByteArrayOutputStream(payload.size)
            val heapChunk = ByteBuffer.allocate(300)
            val directChunk = ByteBuffer.allocateDirect(512)
            var useDirect = false
            var mappedObserved = false
            while (true) {
                val target = if (useDirect) directChunk else heapChunk
                target.clear()
                val count = harness.stream.read(target)
                if (count < 0) break
                if (!mappedObserved) {
                    assertTrue(
                        "Stream should hold active mmap while reading",
                        isMappedInProcSelfMaps(harness.memPath),
                    )
                    mappedObserved = true
                }
                target.flip()
                val bytes = ByteArray(target.remaining())
                target.get(bytes)
                received.write(bytes)
                useDirect = !useDirect
            }

            producer.join(5_000)
            assertNull(producerFailure.get())
            assertTrue(mappedObserved)
            assertArrayEquals(payload, received.toByteArray())

            harness.stream.close()
            assertFalse(
                "close() must deterministically munmap ring",
                isMappedInProcSelfMaps(harness.memPath),
            )
            // Second close must remain idempotent.
            harness.stream.close()
        }
    }

    @Test
    fun copyToTransfersFullPayloadAndSurfacesTerminalError() = runBlocking {
        val payload = ByteArray(4096 * 3 + 77) { index -> (index * 17 + 3).toByte() }
        createHarness(capacity = 4096, slotBytes = 1024).use { harness ->
            val (producer, producerFailure) = startProducer(harness, payload)
            val out = ByteArrayOutputStream(payload.size)
            val total = harness.stream.copyTo(out)
            producer.join(5_000)
            assertNull(producerFailure.get())
            assertEquals(payload.size.toLong(), total)
            assertArrayEquals(payload, out.toByteArray())
            harness.stream.close()
            assertFalse(isMappedInProcSelfMaps(harness.memPath))
        }

        createHarness(capacity = 4096, slotBytes = 1024).use { harness ->
            val (producer, producerFailure) = startProducer(
                harness,
                ByteArray(500) { 0x5A },
                terminalError = "producer failure",
            )
            val out = ByteArrayOutputStream()
            val error = assertThrows(IOException::class.java) {
                runBlocking { harness.stream.copyTo(out) }
            }
            assertEquals("producer failure", error.message)
            producer.join(5_000)
            assertNull(producerFailure.get())
            harness.stream.close()
            assertFalse(isMappedInProcSelfMaps(harness.memPath))
        }
    }

    @Test
    fun closeBeforeFirstReadSkipsMmapAndRejectsSubsequentReads() = runBlocking {
        createHarness(capacity = 4096, slotBytes = 1024).use { harness ->
            harness.stream.close()
            assertFalse(isMappedInProcSelfMaps(harness.memPath))
            val error = assertThrows(IOException::class.java) {
                runBlocking { harness.stream.read(ByteBuffer.allocate(16)) }
            }
            assertTrue(error.message?.contains("closed") == true)
        }
    }

    private companion object {
        const val O_RDONLY = 0
        const val O_RDWR = 2
        const val FIFO_MODE = 384 // 0600
    }
}
