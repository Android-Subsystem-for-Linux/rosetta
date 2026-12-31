package com.github.asl.gobind

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Collections
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class GoBufferTest {
    @Test
    fun nativeEndianPrimitivesAndEmptyValuesRoundTrip() {
        val buf = ByteBuffer.allocate(256).order(ByteOrder.nativeOrder())
        val writer = GoBufferWriter(buf)
        writer.writeBool(true)
        writer.writeBool(false)
        writer.writeInt32(0x01020304)
        writer.writeInt32(Int.MIN_VALUE)
        writer.writeInt64(0x0102030405060708L)
        writer.writeInt64(Long.MIN_VALUE)
        writer.writeFloat32(3.5f)
        writer.writeFloat32(Float.NEGATIVE_INFINITY)
        writer.writeFloat64(-123.75)
        writer.writeFloat64(Double.POSITIVE_INFINITY)
        writer.writeBytes(ByteArray(0))
        writer.writeBytes(byteArrayOf(1, 2, 3, -1))
        writer.writeString("")
        writer.writeString("hello\u0000world")
        buf.flip()

        // Verify native byte order layout of the first Int32 written at offset 2.
        val expectedFirstByte: Byte = if (ByteOrder.nativeOrder() == ByteOrder.LITTLE_ENDIAN) {
            0x04
        } else {
            0x01
        }
        assertEquals(expectedFirstByte, buf.get(2))

        val reader = GoBufferReader(buf)
        assertTrue(reader.readBool())
        assertFalse(reader.readBool())
        assertEquals(0x01020304, reader.readInt32())
        assertEquals(Int.MIN_VALUE, reader.readInt32())
        assertEquals(0x0102030405060708L, reader.readInt64())
        assertEquals(Long.MIN_VALUE, reader.readInt64())
        assertEquals(3.5f, reader.readFloat32(), 0.0f)
        assertEquals(Float.NEGATIVE_INFINITY, reader.readFloat32(), 0.0f)
        assertEquals(-123.75, reader.readFloat64(), 0.0)
        assertEquals(Double.POSITIVE_INFINITY, reader.readFloat64(), 0.0)
        assertArrayEquals(ByteArray(0), reader.readBytes())
        assertArrayEquals(byteArrayOf(1, 2, 3, -1), reader.readBytes())
        assertEquals("", reader.readString())
        assertEquals("hello\u0000world", reader.readString())
        assertEquals(0, buf.remaining())
        assertThrows(GoException::class.java) { reader.readBool() }
    }

    @Test
    fun validUnicodeStringsMatchEncodeToByteArray() {
        val samples = listOf(
            "",
            "ascii-only 0123456789 !@#",
            "two-byte café привет \u0080\u07FF",
            "three-byte 中文测试 \u0800\uD7FF\uE000\uFFFF",
            "four-byte 🚀😀 \uD800\uDC00\uDBFF\uDFFF",
            "mixed\u0000aé中🚀z",
        )
        for (sample in samples) {
            val expected = sample.encodeToByteArray()
            assertEquals(expected.size, GoBufferWriter.utf8Length(sample))

            val rawBuf = ByteBuffer.allocate(expected.size).order(ByteOrder.nativeOrder())
            GoBufferWriter(rawBuf).writeRawUtf8(sample)
            assertEquals(0, rawBuf.remaining())
            assertArrayEquals(expected, rawBuf.array())

            val framedBuf = ByteBuffer.allocate(4 + expected.size).order(ByteOrder.nativeOrder())
            GoBufferWriter(framedBuf).writeString(sample)
            framedBuf.flip()
            assertEquals(sample, GoBufferReader(framedBuf).readString())
            assertEquals(0, framedBuf.remaining())
        }
    }

    @Test
    fun loneSurrogatesEncodeAsThreeByteReplacementChar() {
        val replacement = byteArrayOf(0xEF.toByte(), 0xBF.toByte(), 0xBD.toByte())
        val rocket = byteArrayOf(0xF0.toByte(), 0x9F.toByte(), 0x9A.toByte(), 0x80.toByte())
        val cases = listOf(
            Triple("\uD800", replacement, "\uFFFD"),
            Triple("\uDC00", replacement, "\uFFFD"),
            Triple(
                "x\uD800y",
                byteArrayOf('x'.code.toByte()) + replacement + byteArrayOf('y'.code.toByte()),
                "x\uFFFDy",
            ),
            Triple("\uDC00\uD800", replacement + replacement, "\uFFFD\uFFFD"),
            Triple("\uD800\uD83D\uDE80", replacement + rocket, "\uFFFD🚀"),
            Triple("\uD83D\uDE80\uDBFF", rocket + replacement, "🚀\uFFFD"),
        )
        for ((input, expectedBytes, expectedDecoded) in cases) {
            assertEquals(expectedBytes.size, GoBufferWriter.utf8Length(input))

            val rawBuf = ByteBuffer.allocate(expectedBytes.size).order(ByteOrder.nativeOrder())
            GoBufferWriter(rawBuf).writeRawUtf8(input)
            assertEquals(0, rawBuf.remaining())
            assertArrayEquals(expectedBytes, rawBuf.array())

            val framedBuf = ByteBuffer.allocate(4 + expectedBytes.size)
                .order(ByteOrder.nativeOrder())
            GoBufferWriter(framedBuf).writeString(input)
            framedBuf.flip()
            assertEquals(expectedDecoded, GoBufferReader(framedBuf).readString())
            assertEquals(0, framedBuf.remaining())
        }
    }

    @Test
    fun readerEnforcesRemainingNotCapacity() {
        val backing = ByteArray(GoCallFrame.FRAME_SIZE) { 0x5A.toByte() }
        val buf = ByteBuffer.wrap(backing).order(ByteOrder.nativeOrder())
        buf.position(0)
        buf.limit(2)

        val reader = GoBufferReader(buf)
        assertThrows(GoException::class.java) { reader.readInt32() }
        assertThrows(GoException::class.java) { reader.readInt64() }
        assertThrows(GoException::class.java) { reader.readFloat32() }
        assertThrows(GoException::class.java) { reader.readFloat64() }
        assertThrows(GoException::class.java) { reader.readRawUtf8(3) }
        assertThrows(GoException::class.java) { reader.readRawUtf8(-1) }
        assertEquals("", reader.readRawUtf8(0))
        assertTrue(reader.readBool())
        assertTrue(reader.readBool())
        assertThrows(GoException::class.java) { reader.readBool() }

        val claimedLenBuf = ByteBuffer.wrap(backing).order(ByteOrder.nativeOrder())
        claimedLenBuf.putInt(0, 10)
        claimedLenBuf.position(0)
        claimedLenBuf.limit(6)
        assertThrows(GoException::class.java) { GoBufferReader(claimedLenBuf).readBytes() }

        claimedLenBuf.position(0)
        assertThrows(GoException::class.java) { GoBufferReader(claimedLenBuf).readString() }

        claimedLenBuf.putInt(0, -1)
        claimedLenBuf.position(0)
        assertThrows(GoException::class.java) { GoBufferReader(claimedLenBuf).readBytes() }

        claimedLenBuf.position(0)
        assertThrows(GoException::class.java) { GoBufferReader(claimedLenBuf).readString() }
    }

    @Test
    fun callFramePoolBorrowsReturnsAndHandlesConcurrentOverflow() {
        val initial = List(8) { GoCallFrame.acquire() }
        val initialAddrs = initial.map { it.addr }.toSet()
        assertEquals(8, initialAddrs.size)
        for (frame in initial) {
            assertNotEquals(0L, frame.addr)
            assertEquals(GoCallFrame.FRAME_SIZE, frame.buf.capacity())
            assertEquals(ByteOrder.nativeOrder(), frame.buf.order())
            assertEquals(frame.addr + GoCallFrame.HEADER_SIZE, frame.inlineAddr())
            frame.release()
        }

        val reused = List(8) { GoCallFrame.acquire() }
        assertEquals(initialAddrs, reused.map { it.addr }.toSet())
        reused.forEach { it.release() }

        val threadCount = 16
        val allAcquired = CountDownLatch(threadCount)
        val allowRelease = CountDownLatch(1)
        val observedAddrs = Collections.synchronizedSet(HashSet<Long>())
        val failure = AtomicReference<Throwable?>()
        val threads = List(threadCount) { idx ->
            Thread {
                val frame = GoCallFrame.acquire()
                try {
                    observedAddrs.add(frame.addr)
                    val writer = frame.inlineWriter(8)
                    val expectedVal = idx.toLong() * 1_000_003L
                    writer.writeInt64(expectedVal)
                    allAcquired.countDown()
                    assertTrue(allowRelease.await(10, TimeUnit.SECONDS))
                    assertEquals(expectedVal, frame.buf.getLong(GoCallFrame.HEADER_SIZE))
                } catch (t: Throwable) {
                    failure.compareAndSet(null, t)
                } finally {
                    frame.release()
                }
            }.apply { start() }
        }
        assertTrue(allAcquired.await(10, TimeUnit.SECONDS))
        assertEquals(threadCount, observedAddrs.size)
        allowRelease.countDown()
        threads.forEach { it.join(10_000) }
        assertEquals(null, failure.get())

        val postOverflow = List(8) { GoCallFrame.acquire() }
        assertEquals(8, postOverflow.map { it.addr }.toSet().size)
        postOverflow.forEach { it.release() }
    }

    @Test
    fun withWireInputSupportsZeroInlineAndOverflowPayloads() {
        val frame = GoCallFrame.acquire()
        try {
            verifyWireInputSize(frame, 0)
            verifyWireInputSize(null, 0)
            verifyWireInputSize(frame, GoCallFrame.INLINE_CAP)
            verifyWireInputSize(null, GoCallFrame.INLINE_CAP)
            verifyWireInputSize(frame, GoCallFrame.INLINE_CAP + 1)
            verifyWireInputSize(null, GoCallFrame.INLINE_CAP + 1)
            assertThrows(IllegalArgumentException::class.java) {
                GoCallFrame.withWireInput(frame, -1, write = {}, call = { _, _ -> })
            }
        } finally {
            frame.release()
        }
    }

    private fun verifyWireInputSize(frame: GoCallFrame?, size: Int) {
        val payload = ByteArray(size) { i -> ((i * 31) and 0xFF).toByte() }
        var writeCalled = false
        val readBack = GoCallFrame.withWireInput(
            frame = frame,
            size = size,
            write = { w ->
                writeCalled = true
                w.writeRawBytes(payload)
            },
        ) { inAddr, inLen ->
            assertEquals(size, inLen)
            if (size == 0) {
                assertEquals(0L, inAddr)
            } else {
                assertNotEquals(0L, inAddr)
                if (frame != null && size <= GoCallFrame.INLINE_CAP) {
                    assertEquals(frame.inlineAddr(), inAddr)
                } else if (frame != null) {
                    assertNotEquals(frame.inlineAddr(), inAddr)
                }
            }
            GoCallFrame.readRawBytes(GoCallFrame.wrapNativeBuffer(inAddr, inLen))
        }
        assertEquals(size > 0, writeCalled)
        assertArrayEquals(payload, readBack)
    }

    @Test
    fun syncOwnedDescriptorReadableAfterShortInlineWireInputs() {
        val frame = GoCallFrame.acquire()
        try {
            // Simulate Go WriteFrameOwned ([0..7]=len, [8..15]=addr, [16..23]=pinId) after inline
            // wire inputs of 1..8 bytes (short records, strings len 0..3, empty slices).
            for (wireSize in 1..8) {
                val input = ByteArray(wireSize) { idx -> (idx + 1).toByte() }
                val status = GoCallFrame.withWireInput(
                    frame = frame,
                    size = wireSize,
                    write = { it.writeRawBytes(input) },
                ) { inAddr, inLen ->
                    assertEquals(wireSize, inLen)
                    assertArrayEquals(
                        input,
                        GoCallFrame.readRawBytes(GoCallFrame.wrapNativeBuffer(inAddr, inLen)),
                    )
                    val nativeView = GoCallFrame.wrapNativeBuffer(frame.addr, 24)
                    nativeView.putLong(0, 0L)
                    nativeView.putLong(8, 0L)
                    nativeView.putLong(16, 0L)
                    GoRuntime.STATUS_OK
                }
                assertSame(
                    OwnedNativeBuffer.empty(),
                    GoRuntime.takeSyncOwnedBuffer(status, frame),
                )

                // Verify non-zero pinned descriptor fields at offset 16..23 remain readable too.
                GoCallFrame.withWireInput(
                    frame = frame,
                    size = wireSize,
                    write = { it.writeRawBytes(input) },
                ) { _, _ ->
                    val nativeView = GoCallFrame.wrapNativeBuffer(frame.addr, 24)
                    nativeView.putLong(0, 32L)
                    nativeView.putLong(8, 0x1000L + wireSize)
                    nativeView.putLong(16, 0x55AA0000L + wireSize)
                }
                assertEquals(32, frame.readPayloadLength())
                assertEquals(0x1000L + wireSize, frame.readHeapPtr())
                assertEquals(0x55AA0000L + wireSize, frame.readOwnedPinId())
            }

            // Direct zero-byte inlineWriter call must also leave full header range readable.
            frame.inlineWriter(0)
            val nativeView = GoCallFrame.wrapNativeBuffer(frame.addr, 24)
            nativeView.putLong(0, 0L)
            nativeView.putLong(8, 0L)
            nativeView.putLong(16, 0L)
            assertSame(
                OwnedNativeBuffer.empty(),
                GoRuntime.takeSyncOwnedBuffer(GoRuntime.STATUS_OK, frame),
            )
        } finally {
            frame.release()
        }
    }
}
