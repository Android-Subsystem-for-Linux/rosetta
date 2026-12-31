package com.github.asl.gobind

import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class GoRuntimeTest {
    @Test
    fun unloadedRuntimeThrowsIllegalStateAndRunsOnFinally() {
        assertNull(GoRuntime.loadedLibraryName())
        assertThrows(IllegalStateException::class.java) {
            GoRuntime.requireLoaded()
        }

        val buf = OwnedNativeBuffer.allocate(32)
        buf.borrowAddressAndRetain()
        var genericFinallyCalls = 0
        assertThrows(IllegalStateException::class.java) {
            runBlocking {
                GoRuntime.awaitGoCall(
                    decode = { _, _ -> },
                    onFinally = {
                        genericFinallyCalls++
                        buf.releaseBorrow()
                    },
                    start = { 0L },
                )
            }
        }
        assertEquals(1, genericFinallyCalls)
        // Borrow was released, so a stray releaseBorrow must now fail while owner is still open.
        assertThrows(IllegalStateException::class.java) { buf.releaseBorrow() }

        buf.borrowAddressAndRetain()
        var ownedFinallyCalls = 0
        assertThrows(IllegalStateException::class.java) {
            runBlocking {
                GoRuntime.awaitGoCallOwned(
                    onFinally = {
                        ownedFinallyCalls++
                        buf.releaseBorrow()
                    },
                    start = { 0L },
                )
            }
        }
        assertEquals(1, ownedFinallyCalls)
        assertThrows(IllegalStateException::class.java) { buf.releaseBorrow() }
        buf.close()
    }

    @Test
    fun loadWithBlankLibraryNameThrowsIllegalArgument() {
        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.load("")
        }
        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.load("   ")
        }
    }

    @Test
    fun kotlinHandleTableTracksActiveCountAndValidatesTypes() {
        val before = GoRuntime.activeKotlinHandleCount()
        val id = GoRuntime.insertKotlinHandle("payload")
        assertEquals(before + 1, GoRuntime.activeKotlinHandleCount())
        assertEquals("payload", GoRuntime.getKotlinHandle(id, String::class.java))
        assertThrows(GoException::class.java) {
            GoRuntime.getKotlinHandle(id, StringBuilder::class.java)
        }
        assertThrows(GoException::class.java) {
            GoRuntime.getKotlinHandle(999_999L, String::class.java)
        }
        assertEquals(7L, GoRuntime.requireHandle(7L))
        assertThrows(GoException::class.java) {
            GoRuntime.requireHandle(0L)
        }
    }

    @Test
    fun wrapNativeBufferShortCircuitsEmptyOrNull() {
        assertSame(GoCallFrame.EMPTY_BUFFER, GoCallFrame.wrapNativeBuffer(0L, 0))
        assertSame(GoCallFrame.EMPTY_BUFFER, GoCallFrame.wrapNativeBuffer(0L, 16))
        assertSame(GoCallFrame.EMPTY_BUFFER, GoCallFrame.wrapNativeBuffer(1024L, 0))
        assertSame(GoCallFrame.EMPTY_BUFFER, GoCallFrame.wrapNativeBuffer(1024L, -4))
        assertTrue(GoCallFrame.EMPTY_BUFFER.isReadOnly)
        assertEquals(0, GoCallFrame.EMPTY_BUFFER.remaining())
        assertEquals(ByteOrder.nativeOrder(), GoCallFrame.EMPTY_BUFFER.order())
        assertArrayEquals(ByteArray(0), GoCallFrame.readRawBytes(GoCallFrame.EMPTY_BUFFER))
        assertEquals("", GoCallFrame.readUtf8(GoCallFrame.EMPTY_BUFFER))
        GoRuntime.checkAsyncStartError(0L)
    }

    @Test
    fun directBufferAddrValidatesAndOffsetsPosition() {
        val emptyDirect = ByteBuffer.allocateDirect(0)
        assertEquals(0L, GoCallFrame.directBufferAddr(emptyDirect, "empty"))

        val direct = ByteBuffer.allocateDirect(16)
        val baseAddr = GoCallFrame.directBufferAddr(direct, "buf")
        assertNotEquals(0L, baseAddr)

        direct.position(4)
        direct.limit(10)
        assertEquals(baseAddr + 4L, GoCallFrame.directBufferAddr(direct, "buf"))

        direct.position(10)
        assertEquals(0L, GoCallFrame.directBufferAddr(direct, "exhausted"))

        assertThrows(IllegalArgumentException::class.java) {
            GoCallFrame.directBufferAddr(ByteBuffer.allocate(8), "heap")
        }
        assertThrows(IllegalArgumentException::class.java) {
            GoCallFrame.directBufferAddr(ByteBuffer.allocateDirect(8).asReadOnlyBuffer(), "ro")
        }
    }

    @Test
    fun syncFrameLayoutAndOwnedPinDecodeRoundTrip() {
        val frame = GoCallFrame.acquire()
        try {
            writeFrameHeader(frame, -42L, 0L)
            GoRuntime.checkSyncStatus(GoRuntime.STATUS_OK, frame)
            assertEquals(-42L, frame.readScalar())
            assertEquals(0L, frame.readHeapPtr())

            writeFrameInlineBytes(frame, ByteArray(0))
            assertArrayEquals(ByteArray(0), GoRuntime.takeSyncBytes(GoRuntime.STATUS_OK, frame))

            val payload = byteArrayOf(1, 2, 3, 4)
            writeFrameInlineBytes(frame, payload)
            assertArrayEquals(payload, GoRuntime.takeSyncBytes(GoRuntime.STATUS_OK, frame))

            writeFrameInlineString(frame, "hello\u0000🚀")
            assertEquals("hello\u0000🚀", GoRuntime.takeSyncString(GoRuntime.STATUS_OK, frame))

            writeFrameHeader(frame, 12L, 0L)
            frame.inlineWriter(12).apply {
                writeInt32(99)
                writeInt64(1234L)
            }
            val decoded = GoRuntime.takeSyncRecord(GoRuntime.STATUS_OK, frame) { r ->
                r.readInt32() to r.readInt64()
            }
            assertEquals(99 to 1234L, decoded)

            // Sync owned frame layout: [0..7]=len, [8..15]=addr, [16..23]=pinId.
            writeFrameHeader(frame, 0L, 0L)
            frame.buf.putLong(16, 0L)
            assertSame(
                OwnedNativeBuffer.empty(),
                GoRuntime.takeSyncOwnedBuffer(GoRuntime.STATUS_OK, frame),
            )
            frame.buf.putLong(16, 0x0102030405060708L)
            assertEquals(0x0102030405060708L, frame.readOwnedPinId())

            writeFrameInlineString(frame, "boom\u0000err")
            val err = assertThrows(GoException::class.java) {
                GoRuntime.takeSyncOwnedBuffer(GoRuntime.STATUS_ERROR, frame)
            }
            assertEquals("boom\u0000err", err.message)

            writeFrameInlineString(frame, "aborted")
            val canceled = assertThrows(CancellationException::class.java) {
                GoRuntime.checkSyncStatus(GoRuntime.STATUS_CANCELED, frame)
            }
            assertEquals("aborted", canceled.message)
        } finally {
            frame.release()
        }
    }

    @Test
    fun syncFrameHandlesMaxInlinePayload() {
        val frame = GoCallFrame.acquire()
        try {
            val maxBytes = ByteArray(GoCallFrame.INLINE_CAP) { i -> (i and 0xFF).toByte() }
            writeFrameInlineBytes(frame, maxBytes)
            assertEquals(GoCallFrame.INLINE_CAP, frame.readPayloadLength())
            assertEquals(0L, frame.readHeapPtr())
            assertArrayEquals(maxBytes, GoRuntime.takeSyncBytes(GoRuntime.STATUS_OK, frame))

            val maxAscii = "a".repeat(GoCallFrame.INLINE_CAP)
            writeFrameInlineString(frame, maxAscii)
            assertEquals(0L, frame.readHeapPtr())
            assertEquals(maxAscii, GoRuntime.takeSyncString(GoRuntime.STATUS_OK, frame))
        } finally {
            frame.release()
        }
    }

    @Test
    fun ownedNativeBufferEmptyIsReadOnlyAndReusableAfterClose() {
        val empty = OwnedNativeBuffer.empty()
        assertEquals(0, empty.size)
        assertTrue(empty.asReadOnlyBuffer().isReadOnly)
        assertEquals(0, empty.asReadOnlyBuffer().remaining())
        assertEquals(ByteOrder.nativeOrder(), empty.asReadOnlyBuffer().order())
        assertArrayEquals(ByteArray(0), empty.toByteArray())
        assertEquals(0L, empty.borrowAddressAndRetain())
        empty.releaseBorrow()
        assertThrows(IllegalStateException::class.java) { empty.asWritableBuffer() }

        // Closing the static singleton must remain a no-op so later callers stay unaffected.
        empty.close()
        assertEquals(0L, empty.borrowAddressAndRetain())
        assertEquals(0, empty.asReadOnlyBuffer().remaining())
    }

    @Test
    fun ownedNativeBufferAllocateWriteReadAndClose() {
        assertThrows(IllegalArgumentException::class.java) { OwnedNativeBuffer.allocate(-1) }

        val zero = OwnedNativeBuffer.allocate(0)
        assertEquals(0, zero.size)
        assertFalse(zero.asWritableBuffer().isReadOnly)
        assertEquals(0L, zero.borrowAddressAndRetain())
        zero.releaseBorrow()
        zero.close()
        zero.close()
        assertThrows(IllegalStateException::class.java) { zero.asWritableBuffer() }
        assertThrows(IllegalStateException::class.java) { zero.asReadOnlyBuffer() }
        assertThrows(IllegalStateException::class.java) { zero.toByteArray() }
        assertThrows(IllegalStateException::class.java) { zero.borrowAddressAndRetain() }

        val expected = ByteArray(64) { i -> ((i * 13) xor 0x5A).toByte() }
        val buf = OwnedNativeBuffer.allocate(expected.size)
        buf.asWritableBuffer().put(expected)

        val ro = buf.asReadOnlyBuffer()
        assertTrue(ro.isReadOnly)
        assertEquals(ByteOrder.nativeOrder(), ro.order())
        assertEquals(expected.size, ro.remaining())
        assertArrayEquals(expected, GoCallFrame.readRawBytes(ro))
        assertArrayEquals(expected, buf.toByteArray())

        buf.close()
        buf.close()
        assertThrows(IllegalStateException::class.java) { buf.asReadOnlyBuffer() }
        assertThrows(IllegalStateException::class.java) { buf.asWritableBuffer() }
        assertThrows(IllegalStateException::class.java) { buf.toByteArray() }
        assertThrows(IllegalStateException::class.java) { buf.borrowAddressAndRetain() }
    }

    @Test
    fun ownedNativeBufferBorrowsKeepMemoryAliveUntilReleased() {
        val pattern = ByteArray(128) { i -> ((i * 7) + 3).toByte() }
        val buf = OwnedNativeBuffer.allocate(pattern.size)
        buf.asWritableBuffer().put(pattern)
        // Stray releaseBorrow while owner is open and no borrow is active must throw without freeing.
        assertThrows(IllegalStateException::class.java) { buf.releaseBorrow() }
        assertArrayEquals(pattern, buf.toByteArray())

        val addr1 = buf.borrowAddressAndRetain()
        val addr2 = buf.borrowAddressAndRetain()
        assertNotEquals(0L, addr1)
        assertEquals(addr1, addr2)

        // Owner closes early while two borrows remain active.
        buf.close()
        assertThrows(IllegalStateException::class.java) { buf.asReadOnlyBuffer() }
        assertThrows(IllegalStateException::class.java) { buf.borrowAddressAndRetain() }
        assertArrayEquals(
            pattern,
            GoCallFrame.readRawBytes(GoCallFrame.wrapNativeBuffer(addr1, pattern.size)),
        )

        buf.releaseBorrow()
        assertArrayEquals(
            pattern,
            GoCallFrame.readRawBytes(GoCallFrame.wrapNativeBuffer(addr2, pattern.size)),
        )

        buf.releaseBorrow()
        assertThrows(IllegalStateException::class.java) { buf.releaseBorrow() }
    }

    @Test
    fun ownedNativeBufferConcurrentBorrowsAndCloseNeverCorruptMemory() {
        val pattern = ByteArray(256) { i -> (i xor 0xA5).toByte() }
        val buf = OwnedNativeBuffer.allocate(pattern.size)
        buf.asWritableBuffer().put(pattern)

        val workers = 8
        val started = CountDownLatch(workers)
        val allowClose = CountDownLatch(1)
        val successfulBorrows = AtomicInteger(0)
        val rejectedAfterClose = AtomicInteger(0)
        val failure = AtomicReference<Throwable?>()

        val threads = List(workers) {
            Thread {
                started.countDown()
                try {
                    repeat(500) { iter ->
                        if (iter == 10) allowClose.countDown()
                        val addr = try {
                            buf.borrowAddressAndRetain()
                        } catch (_: IllegalStateException) {
                            rejectedAfterClose.incrementAndGet()
                            return@repeat
                        }
                        try {
                            val bytes = GoCallFrame.readRawBytes(
                                GoCallFrame.wrapNativeBuffer(addr, pattern.size),
                            )
                            assertArrayEquals(pattern, bytes)
                            successfulBorrows.incrementAndGet()
                        } finally {
                            buf.releaseBorrow()
                        }
                    }
                } catch (t: Throwable) {
                    failure.compareAndSet(null, t)
                }
            }.apply { start() }
        }

        assertTrue(started.await(10, TimeUnit.SECONDS))
        assertTrue(allowClose.await(10, TimeUnit.SECONDS))
        buf.close()
        threads.forEach { it.join(10_000) }
        assertNull(failure.get())
        assertTrue(successfulBorrows.get() > 0)
        assertTrue(rejectedAfterClose.get() > 0)
    }

    @Test
    fun eventLoopParseBatchDecodesAllKindsAndInlineAlignment() {
        val pinPayload = byteArrayOf(10, 20, 30, 40, 50)
        val pinMem = GoCallFrame.allocNative(pinPayload.size)
        try {
            GoCallFrame.wrapNativeBuffer(pinMem, pinPayload.size).put(pinPayload)
            val batch = ByteBuffer.allocateDirect(1024).order(ByteOrder.nativeOrder())
            var off = 0
            // 5-byte inline payload pads to 8 bytes (+64 total).
            off = writeEventHeader(
                batch,
                off,
                GoEventLoop.EV_GO_DONE,
                GoRuntime.STATUS_OK,
                id = 11L,
                argA = 0x1122334455667788L,
                dataLen = 5,
                flags = GoEventLoop.FLAG_INLINE,
                inlineBytes = "hello".encodeToByteArray(),
            )
            // Empty owned return (FLAG_OWNED without FLAG_GO_PIN) must not ack any pin.
            off = writeEventHeader(
                batch,
                off,
                GoEventLoop.EV_GO_DONE,
                GoRuntime.STATUS_OK,
                id = 12L,
                flags = GoEventLoop.FLAG_OWNED,
            )
            off = writeEventHeader(batch, off, GoEventLoop.EV_CANCEL_KT, 0, id = 77L)
            off = writeEventHeader(batch, off, GoEventLoop.EV_DROP_KT_HANDLE, 0, id = 88L)
            off = writeEventHeader(
                batch,
                off,
                GoEventLoop.EV_INVOKE_KT_SYNC,
                aux = 7,
                id = 99L,
                argA = 123L,
                argB = -5L,
                dataLen = 1,
                flags = GoEventLoop.FLAG_INLINE,
                inlineBytes = byteArrayOf(42),
            )
            off = writeEventHeader(
                batch,
                off,
                GoEventLoop.EV_INVOKE_KT_ASYNC,
                aux = 8,
                id = 100L,
                argA = 456L,
                argB = 999L,
                dataAddr = pinMem,
                pinId = 702L,
                dataLen = pinPayload.size,
                flags = GoEventLoop.FLAG_GO_PIN,
            )

            val handler = RecordingEventHandler()
            val ackedPins = ArrayList<Long>()
            val inlineView = batch.duplicate().asReadOnlyBuffer().order(ByteOrder.nativeOrder())
            GoEventLoop.parseBatch(batch, inlineView, off, handler) { ackedPins += it }

            assertEquals(
                listOf(
                    "done:11:0:${0x1122334455667788L}:hello:false",
                    "done:12:0:0::true",
                    "cancel:77",
                    "drop:88",
                    "sync:99:7:123:-5:[42]",
                    "async:100:8:456:999:[10, 20, 30, 40, 50]",
                ),
                handler.recorded,
            )
            assertEquals(listOf(702L), ackedPins)
        } finally {
            GoCallFrame.freeNative(pinMem)
        }
    }

    @Test
    fun eventLoopParseBatchAcksPinOnFailureAndStopsOnTruncatedInline() {
        val pinMem = GoCallFrame.allocNative(4)
        try {
            GoCallFrame.wrapNativeBuffer(pinMem, 4).putInt(0x01020304)
            val batch = ByteBuffer.allocateDirect(512).order(ByteOrder.nativeOrder())
            var off = 0
            off = writeEventHeader(
                batch,
                off,
                GoEventLoop.EV_GO_DONE,
                GoRuntime.STATUS_ERROR,
                id = 13L,
                dataAddr = pinMem,
                pinId = 701L,
                dataLen = 4,
                flags = GoEventLoop.FLAG_GO_PIN,
            )
            off = writeEventHeader(batch, off, GoEventLoop.EV_CANCEL_KT, 0, id = 78L)

            val handler = RecordingEventHandler(failCallId = 13L)
            val ackedPins = ArrayList<Long>()
            val inlineView = batch.duplicate().asReadOnlyBuffer().order(ByteOrder.nativeOrder())
            GoEventLoop.parseBatch(batch, inlineView, off, handler) { ackedPins += it }

            assertEquals(listOf("done:13:throwing", "cancel:78"), handler.recorded)
            assertEquals(listOf(701L), ackedPins)

            // Truncated inline event must stop safely without throwing or dispatching.
            val truncated = ByteBuffer.allocateDirect(GoEventLoop.HEADER_SIZE + 4)
                .order(ByteOrder.nativeOrder())
            writeEventHeader(
                truncated,
                0,
                GoEventLoop.EV_GO_DONE,
                GoRuntime.STATUS_OK,
                id = 14L,
                dataLen = 100,
                flags = GoEventLoop.FLAG_INLINE,
            )
            val truncatedHandler = RecordingEventHandler()
            GoEventLoop.parseBatch(
                truncated,
                truncated.duplicate().asReadOnlyBuffer().order(ByteOrder.nativeOrder()),
                GoEventLoop.HEADER_SIZE + 4,
                truncatedHandler,
            ) {}
            assertTrue(truncatedHandler.recorded.isEmpty())
        } finally {
            GoCallFrame.freeNative(pinMem)
        }
    }

    private class RecordingEventHandler(private val failCallId: Long = -1L) :
        GoEventLoop.EventHandler {
        val recorded = ArrayList<String>()

        override fun onGoDone(
            callId: Long,
            status: Int,
            scalar: Long,
            data: ByteBuffer,
            owned: OwnedNativeBuffer?,
        ) {
            if (callId == failCallId) {
                recorded += "done:$callId:throwing"
                error("simulated handler failure")
            }
            val text = GoCallFrame.readUtf8(data)
            recorded += "done:$callId:$status:$scalar:$text:${owned === OwnedNativeBuffer.empty()}"
        }

        override fun onCancelKotlinCall(cbId: Long) {
            recorded += "cancel:$cbId"
        }

        override fun onDropKotlinHandle(handle: Long) {
            recorded += "drop:$handle"
        }

        override fun onInvokeKotlinSync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
        ) {
            val bytes = GoCallFrame.readRawBytes(argsBuf)
            recorded += "sync:$cbId:$methodId:$handle:$arg0:${bytes.contentToString()}"
        }

        override fun onInvokeKotlinAsync(
            cbId: Long,
            methodId: Int,
            handle: Long,
            arg0: Long,
            argsBuf: ByteBuffer,
        ) {
            val bytes = GoCallFrame.readRawBytes(argsBuf)
            recorded += "async:$cbId:$methodId:$handle:$arg0:${bytes.contentToString()}"
        }
    }

    private fun writeFrameHeader(frame: GoCallFrame, valOrLen: Long, heapPtr: Long) {
        frame.buf.putLong(0, valOrLen)
        frame.buf.putLong(8, heapPtr)
    }

    private fun writeFrameInlineBytes(frame: GoCallFrame, bytes: ByteArray) {
        writeFrameHeader(frame, bytes.size.toLong(), 0L)
        if (bytes.isNotEmpty()) {
            frame.inlineWriter(bytes.size).writeRawBytes(bytes)
        }
    }

    private fun writeFrameInlineString(frame: GoCallFrame, value: String) {
        val len = GoBufferWriter.utf8Length(value)
        writeFrameHeader(frame, len.toLong(), 0L)
        if (len > 0) {
            frame.inlineWriter(len).writeRawUtf8(value)
        }
    }

    private fun writeEventHeader(
        buf: ByteBuffer,
        offset: Int,
        kind: Int,
        aux: Int,
        id: Long,
        argA: Long = 0L,
        argB: Long = 0L,
        dataAddr: Long = 0L,
        pinId: Long = 0L,
        dataLen: Int = 0,
        flags: Int = 0,
        inlineBytes: ByteArray? = null,
    ): Int {
        buf.putInt(offset, kind)
        buf.putInt(offset + 4, aux)
        buf.putLong(offset + 8, id)
        buf.putLong(offset + 16, argA)
        buf.putLong(offset + 24, argB)
        buf.putLong(offset + 32, dataAddr)
        buf.putLong(offset + 40, pinId)
        buf.putInt(offset + 48, dataLen)
        buf.putInt(offset + 52, flags)
        var next = offset + GoEventLoop.HEADER_SIZE
        if (inlineBytes != null) {
            for (i in inlineBytes.indices) {
                buf.put(next + i, inlineBytes[i])
            }
            next += GoEventLoop.alignUp8(inlineBytes.size)
        }
        return next
    }
}
