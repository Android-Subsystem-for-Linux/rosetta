package com.github.asl.gobind

import com.sun.jna.Pointer
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlinx.coroutines.CancellationException
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class GoRuntimeTest {
    @Test
    fun unloadedRuntimeThrowsIllegalState() {
        assertNull(GoRuntime.loadedLibraryName())
        assertThrows(IllegalStateException::class.java) {
            GoRuntime.requireLoaded()
        }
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
    fun wrapNativeAndPointerBuffersShortCircuitEmptyOrNull() {
        assertSame(GoRuntime.EMPTY_NATIVE_BUFFER, GoRuntime.wrapNativeBuffer(0L, 0))
        assertSame(GoRuntime.EMPTY_NATIVE_BUFFER, GoRuntime.wrapNativeBuffer(0L, 16))
        assertSame(GoRuntime.EMPTY_NATIVE_BUFFER, GoRuntime.wrapNativeBuffer(1024L, 0))
        assertSame(GoRuntime.EMPTY_NATIVE_BUFFER, GoRuntime.wrapNativeBuffer(1024L, -4))
        assertSame(GoRuntime.EMPTY_NATIVE_BUFFER, GoRuntime.wrapPointerBuffer(null, 16))
        assertSame(GoRuntime.EMPTY_NATIVE_BUFFER, GoRuntime.wrapPointerBuffer(Pointer.NULL, 16))
        assertTrue(GoRuntime.EMPTY_NATIVE_BUFFER.isReadOnly)
        assertEquals(0, GoRuntime.EMPTY_NATIVE_BUFFER.remaining())
        assertEquals(ByteOrder.nativeOrder(), GoRuntime.EMPTY_NATIVE_BUFFER.order())
        assertArrayEquals(ByteArray(0), GoRuntime.readRawBytes(GoRuntime.EMPTY_NATIVE_BUFFER))
        assertEquals("", GoRuntime.readUtf8(GoRuntime.EMPTY_NATIVE_BUFFER))
        GoRuntime.checkAsyncStartError(0L)
    }

    @Test
    fun directBufferAddrValidatesAndOffsetsPosition() {
        val emptyDirect = ByteBuffer.allocateDirect(0)
        assertEquals(0L, GoRuntime.directBufferAddr(emptyDirect, "empty"))

        val direct = ByteBuffer.allocateDirect(16)
        val baseAddr = GoRuntime.directBufferAddr(direct, "buf")
        assertNotEquals(0L, baseAddr)

        direct.position(4)
        direct.limit(10)
        assertEquals(baseAddr + 4L, GoRuntime.directBufferAddr(direct, "buf"))

        direct.position(10)
        assertEquals(0L, GoRuntime.directBufferAddr(direct, "exhausted"))

        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.directBufferAddr(ByteBuffer.allocate(8), "heap")
        }
        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.directBufferAddr(ByteBuffer.allocateDirect(8).asReadOnlyBuffer(), "ro")
        }
    }

    @Test
    fun syncFrameWriteAndReadRoundTrip() {
        val frame = GoCallFrame.acquire()
        try {
            val outFrame = Pointer(frame.addr)

            assertEquals(GoRuntime.STATUS_OK, GoRuntime.writeOutScalar(outFrame, -42L))
            GoRuntime.checkSyncStatus(GoRuntime.STATUS_OK, frame)
            assertEquals(-42L, frame.readScalar())
            assertEquals(0L, frame.readHeapPtr())

            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutBytes(outFrame, GoRuntime.STATUS_OK, ByteArray(0)),
            )
            assertArrayEquals(ByteArray(0), GoRuntime.takeSyncBytes(GoRuntime.STATUS_OK, frame))

            val payload = byteArrayOf(1, 2, 3, 4)
            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutBytes(outFrame, GoRuntime.STATUS_OK, payload),
            )
            assertArrayEquals(payload, GoRuntime.takeSyncBytes(GoRuntime.STATUS_OK, frame))

            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutString(outFrame, GoRuntime.STATUS_OK, "hello\u0000🚀"),
            )
            assertEquals("hello\u0000🚀", GoRuntime.takeSyncString(GoRuntime.STATUS_OK, frame))

            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutString(outFrame, GoRuntime.STATUS_OK, "\uD800"),
            )
            assertEquals("\uFFFD", GoRuntime.takeSyncString(GoRuntime.STATUS_OK, frame))

            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutRecord(outFrame, 12) { w ->
                    w.writeInt32(99)
                    w.writeInt64(1234L)
                },
            )
            val decoded = GoRuntime.takeSyncRecord(GoRuntime.STATUS_OK, frame) { r ->
                r.readInt32() to r.readInt64()
            }
            assertEquals(99 to 1234L, decoded)

            assertEquals(
                GoRuntime.STATUS_ERROR,
                GoRuntime.writeOutError(outFrame, GoRuntime.STATUS_ERROR, "boom\u0000err"),
            )
            val err = assertThrows(GoException::class.java) {
                GoRuntime.checkSyncStatus(GoRuntime.STATUS_ERROR, frame)
            }
            assertEquals("boom\u0000err", err.message)

            assertEquals(
                GoRuntime.STATUS_CANCELED,
                GoRuntime.writeOutError(outFrame, GoRuntime.STATUS_CANCELED, "aborted"),
            )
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
            val outFrame = Pointer(frame.addr)
            val maxBytes = ByteArray(GoCallFrame.INLINE_CAP) { i -> (i and 0xFF).toByte() }
            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutBytes(outFrame, GoRuntime.STATUS_OK, maxBytes),
            )
            assertEquals(GoCallFrame.INLINE_CAP, frame.readPayloadLength())
            assertEquals(0L, frame.readHeapPtr())
            assertArrayEquals(maxBytes, GoRuntime.takeSyncBytes(GoRuntime.STATUS_OK, frame))

            val maxAscii = "a".repeat(GoCallFrame.INLINE_CAP)
            assertEquals(
                GoRuntime.STATUS_OK,
                GoRuntime.writeOutString(outFrame, GoRuntime.STATUS_OK, maxAscii),
            )
            assertEquals(0L, frame.readHeapPtr())
            assertEquals(maxAscii, GoRuntime.takeSyncString(GoRuntime.STATUS_OK, frame))
        } finally {
            frame.release()
        }
    }
}
