package com.github.asl.compat.jna

import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.NativeLong
import com.sun.jna.ptr.IntByReference
import java.io.IOException
import java.nio.file.Files
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class LibCTest {
    private interface Posix : Library {
        @Throws(LastErrorException::class)
        fun open(pathname: String, flags: Int): Int

        @Throws(LastErrorException::class)
        fun close(fd: Int): Int

        @Throws(LastErrorException::class)
        fun socketpair(domain: Int, type: Int, protocol: Int, sv: IntArray): Int

        @Throws(LastErrorException::class)
        fun fcntl(fd: Int, cmd: Int, arg: Int): Int

        @Throws(LastErrorException::class)
        fun read(fd: Int, buf: ByteArray, count: NativeLong): NativeLong

        @Throws(LastErrorException::class)
        fun write(fd: Int, buf: ByteArray, count: NativeLong): NativeLong

        @Throws(LastErrorException::class)
        fun getsockopt(
            sockfd: Int,
            level: Int,
            optname: Int,
            optval: IntArray,
            optlen: IntByReference,
        ): Int
    }

    private val posix: Posix = Native.load("c", Posix::class.java)

    private fun withUnixSocketPair(block: (Int, Int) -> Unit) {
        val fds = IntArray(2)
        assertEquals(0, posix.socketpair(AF_UNIX, SOCK_STREAM, 0, fds))
        try {
            block(fds[0], fds[1])
        } finally {
            runCatching { posix.close(fds[0]) }.onFailure {}
            runCatching { posix.close(fds[1]) }.onFailure {}
        }
    }

    @Test
    fun mmapReadsFullFileAndPageAlignedOffset() {
        val path = Files.createTempFile("asl-libc-mmap-", ".bin")
        val payload = ByteArray(PAGE_SIZE * 2) { index -> (index * 31 + 7).toByte() }
        try {
            Files.write(path, payload)
            val fd = posix.open(path.toString(), O_RDONLY)
            try {
                val full = LibC.mmap(
                    length = payload.size.toLong(),
                    prot = LibC.PROT_READ,
                    flags = LibC.MAP_SHARED,
                    fd = fd,
                    offset = 0L,
                )
                try {
                    val actual = ByteArray(payload.size)
                    full.getByteBuffer(0L, payload.size.toLong()).get(actual)
                    assertArrayEquals(payload, actual)
                } finally {
                    LibC.munmap(full, payload.size.toLong())
                }

                val tail = LibC.mmap(
                    length = PAGE_SIZE.toLong(),
                    prot = LibC.PROT_READ,
                    flags = LibC.MAP_SHARED,
                    fd = fd,
                    offset = PAGE_SIZE.toLong(),
                )
                try {
                    val actualTail = ByteArray(PAGE_SIZE)
                    tail.getByteBuffer(0L, PAGE_SIZE.toLong()).get(actualTail)
                    assertArrayEquals(
                        payload.copyOfRange(PAGE_SIZE, payload.size),
                        actualTail,
                    )
                } finally {
                    LibC.munmap(tail, PAGE_SIZE.toLong())
                }
            } finally {
                posix.close(fd)
            }
        } finally {
            Files.deleteIfExists(path)
        }
    }

    @Test
    fun mmapCapturesErrnoOnClosedFd() {
        val path = Files.createTempFile("asl-libc-badfd-", ".bin")
        try {
            val fd = posix.open(path.toString(), O_RDONLY)
            posix.close(fd)
            val error = assertThrows(IOException::class.java) {
                LibC.mmap(PAGE_SIZE.toLong(), LibC.PROT_READ, LibC.MAP_SHARED, fd, 0L)
            }
            val cause = error.cause as LastErrorException
            assertEquals(EBADF, cause.errorCode)
        } finally {
            Files.deleteIfExists(path)
        }
    }

    @Test
    fun ioctlFionbioTogglesNonBlockingMode() {
        withUnixSocketPair { left, _ ->
            assertEquals(0, posix.fcntl(left, F_GETFL, 0) and O_NONBLOCK)

            LibC.ioctlInt(left, LibC.FIONBIO, 1)
            assertNotEquals(0, posix.fcntl(left, F_GETFL, 0) and O_NONBLOCK)

            val readError = assertThrows(LastErrorException::class.java) {
                posix.read(left, ByteArray(1), NativeLong(1L))
            }
            assertEquals(EAGAIN, readError.errorCode)

            LibC.ioctlInt(left, LibC.FIONBIO, 0)
            assertEquals(0, posix.fcntl(left, F_GETFL, 0) and O_NONBLOCK)
        }
    }

    @Test
    fun ioctlTiocoutqTracksQueuedBytesOnUnixSocket() {
        withUnixSocketPair { writer, reader ->
            assertEquals(0, LibC.ioctlInt(writer, LibC.TIOCOUTQ))

            val payload = ByteArray(256) { it.toByte() }
            assertEquals(
                payload.size.toLong(),
                posix.write(writer, payload, NativeLong(payload.size.toLong())).toLong(),
            )
            val queued = LibC.ioctlInt(writer, LibC.TIOCOUTQ)
            assertTrue("expected TIOCOUTQ >= ${payload.size}, got $queued", queued >= payload.size)

            val drained = ByteArray(payload.size)
            assertEquals(
                payload.size.toLong(),
                posix.read(reader, drained, NativeLong(drained.size.toLong())).toLong(),
            )
            assertArrayEquals(payload, drained)
            assertEquals(0, LibC.ioctlInt(writer, LibC.TIOCOUTQ))
        }
    }

    @Test
    fun setsockoptLingerAppliesKernelOptionAndRejectsNonSocket() {
        withUnixSocketPair { socket, _ ->
            LibC.setsockoptLinger(socket, onOff = true, lingerSeconds = 5)
            val linger = IntArray(2)
            val length = IntByReference(8)
            val rcOn = posix.getsockopt(socket, LibC.SOL_SOCKET, LibC.SO_LINGER, linger, length)
            assertEquals(0, rcOn)
            assertEquals(8, length.value)
            assertNotEquals(0, linger[0])
            assertEquals(5, linger[1])

            LibC.setsockoptLinger(socket, onOff = false, lingerSeconds = -1)
            length.value = 8
            val rcOff = posix.getsockopt(socket, LibC.SOL_SOCKET, LibC.SO_LINGER, linger, length)
            assertEquals(0, rcOff)
            assertEquals(0, linger[0])
        }

        val path = Files.createTempFile("asl-libc-nonsock-", ".bin")
        try {
            val fd = posix.open(path.toString(), O_RDONLY)
            try {
                val error = assertThrows(IOException::class.java) {
                    LibC.setsockoptLinger(fd, onOff = true, lingerSeconds = 1)
                }
                val cause = error.cause as LastErrorException
                assertEquals(ENOTSOCK, cause.errorCode)
            } finally {
                posix.close(fd)
            }
        } finally {
            Files.deleteIfExists(path)
        }
    }

    @Test
    fun argumentValidationRejectsInvalidInputs() {
        assertThrows(IllegalArgumentException::class.java) {
            LibC.mmap(0L, LibC.PROT_READ, LibC.MAP_SHARED, 0, 0L)
        }
        assertThrows(IllegalArgumentException::class.java) {
            LibC.mmap(PAGE_SIZE.toLong(), LibC.PROT_READ, LibC.MAP_SHARED, -1, 0L)
        }
        assertThrows(IllegalArgumentException::class.java) {
            LibC.mmap(PAGE_SIZE.toLong(), LibC.PROT_READ, LibC.MAP_SHARED, 0, -1L)
        }
        assertThrows(IllegalArgumentException::class.java) {
            LibC.ioctlInt(-1, LibC.TIOCOUTQ)
        }
        assertThrows(IllegalArgumentException::class.java) {
            LibC.setsockoptLinger(0, onOff = true, lingerSeconds = -1)
        }
    }

    private companion object {
        const val PAGE_SIZE = 4096
        const val O_RDONLY = 0
        const val AF_UNIX = 1
        const val SOCK_STREAM = 1
        const val F_GETFL = 3
        const val O_NONBLOCK = 0x800
        const val EBADF = 9
        const val EAGAIN = 11
        const val ENOTSOCK = 88
    }
}
