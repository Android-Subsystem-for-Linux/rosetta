package com.github.asl.gobind

import java.nio.ByteBuffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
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
    fun wireBufferRoundTripAndDirectBufferValidation() {
        val writer = GoBufferWriter()
        writer.writeBool(true)
        writer.writeInt32(-7)
        writer.writeInt64(99L)
        writer.writeString("hello\u0000🚀")
        writer.writeBytes(byteArrayOf(1, 2, 3))
        writer.writeBytes(ByteArray(0))

        val reader = GoBufferReader(writer.toByteArray())
        assertEquals(true, reader.readBool())
        assertEquals(-7, reader.readInt32())
        assertEquals(99L, reader.readInt64())
        assertEquals("hello\u0000🚀", reader.readString())
        assertArrayEquals(byteArrayOf(1, 2, 3), reader.readBytes())
        assertArrayEquals(ByteArray(0), reader.readBytes())
        assertThrows(GoException::class.java) { reader.readBool() }

        val emptyDirect = ByteBuffer.allocateDirect(0)
        val (emptyPtr, emptyLen) = GoRuntime.directBufferPointer(emptyDirect, "empty")
        assertNull(emptyPtr)
        assertEquals(0, emptyLen)

        val direct = ByteBuffer.allocateDirect(16)
        direct.position(4)
        direct.limit(10)
        val (ptr, len) = GoRuntime.directBufferPointer(direct, "buf")
        assertNotNull(ptr)
        assertEquals(6, len)

        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.directBufferPointer(ByteBuffer.allocate(8), "heap")
        }
        assertThrows(IllegalArgumentException::class.java) {
            GoRuntime.directBufferPointer(ByteBuffer.allocateDirect(8).asReadOnlyBuffer(), "ro")
        }
    }
}
