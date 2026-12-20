package com.github.asl.gobind

import java.nio.ByteBuffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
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
    fun wireBufferRoundTripHandleMapAndDirectBufferValidation() {
        val writer = GoBufferWriter()
        writer.writeBool(true)
        writer.writeBool(false)
        writer.writeInt32(-0x1234567)
        writer.writeInt64(0x0102030405060708L)
        writer.writeFloat32(3.5f)
        writer.writeFloat64(-123.75)
        writer.writeString("hello\u0000🚀")
        writer.writeString("")
        writer.writeBytes(byteArrayOf(1, 2, 3))
        writer.writeBytes(ByteArray(0))

        val reader = GoBufferReader(writer.toByteArray())
        assertTrue(reader.readBool())
        assertFalse(reader.readBool())
        assertEquals(-0x1234567, reader.readInt32())
        assertEquals(0x0102030405060708L, reader.readInt64())
        assertEquals(3.5f, reader.readFloat32(), 0.0f)
        assertEquals(-123.75, reader.readFloat64(), 0.0)
        assertEquals("hello\u0000🚀", reader.readString())
        assertEquals("", reader.readString())
        assertArrayEquals(byteArrayOf(1, 2, 3), reader.readBytes())
        assertArrayEquals(ByteArray(0), reader.readBytes())
        assertThrows(GoException::class.java) { reader.readBool() }

        val id = GoRuntime.insertKotlinHandle("payload")
        assertEquals("payload", GoRuntime.getKotlinHandle(id, String::class.java))
        assertThrows(GoException::class.java) {
            GoRuntime.getKotlinHandle(id, StringBuilder::class.java)
        }
        assertThrows(GoException::class.java) {
            GoRuntime.getKotlinHandle(999_999L, String::class.java)
        }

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
