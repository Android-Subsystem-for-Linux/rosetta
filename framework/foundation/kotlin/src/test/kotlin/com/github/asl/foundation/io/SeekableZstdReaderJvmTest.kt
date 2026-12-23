package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import java.nio.ByteBuffer
import java.nio.file.Files
import java.nio.file.Path
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * End-to-end host Linux JVM test covering `//tools/zstd-seekable` -> `zstd_seekable` rule ->
 * `libasl.foundation.jvm.so` + `libzstd.so` -> [SeekableZstdReader].
 */
class SeekableZstdReaderJvmTest {
    private interface Posix : Library {
        @Throws(LastErrorException::class)
        fun open(path: String, flags: Int, mode: Int): Int

        @Throws(LastErrorException::class)
        fun close(fd: Int): Int
    }

    private val posix: Posix = Native.load("c", Posix::class.java)

    private inner class RawFdPfd(private var rawFd: Int) : ParcelFileDescriptor(null) {
        override fun getFd(): Int {
            check(rawFd >= 0) { "RawFdPfd already closed" }
            return rawFd
        }

        override fun close() {
            val fd = rawFd
            if (fd >= 0) {
                rawFd = -1
                runCatching { posix.close(fd) }.onFailure {}
            }
        }
    }

    private fun openPosixPfd(path: Path, flags: Int, mode: Int = 0): RawFdPfd =
        RawFdPfd(posix.open(path.toString(), flags, mode))

    @Test
    fun slicedRandomReadDirectBufferAndDecompressToMatchFixture() {
        val rawPath = Path.of(requireNotNull(System.getProperty("asl.seekable.raw")))
        val zstPath = Path.of(requireNotNull(System.getProperty("asl.seekable.zst")))
        val rawBytes = Files.readAllBytes(rawPath)
        val zstBytes = Files.readAllBytes(zstPath)

        val tempDir = Files.createTempDirectory("seekable-zstd-jvm-")
        try {
            // Embed the .zst inside a synthetic container at a non-zero offset (like APK openFd).
            val prefixLen = 4096 + 73
            val containerPath = tempDir.resolve("container.apk")
            val container = ByteArray(prefixLen + zstBytes.size + 512) { 0xCC.toByte() }
            System.arraycopy(zstBytes, 0, container, prefixLen, zstBytes.size)
            Files.write(containerPath, container)

            val reader = openPosixPfd(containerPath, O_RDONLY).use { src ->
                SeekableZstdReader.open(
                    source = src,
                    startOffset = prefixLen.toLong(),
                    length = zstBytes.size.toLong(),
                    cacheFrames = 2,
                )
            }
            reader.use { zstd ->
                assertEquals(rawBytes.size.toLong(), zstd.uncompressedSize)

                // ByteArray path crossing 64 KiB frame boundaries and EOF.
                val ranges = listOf(
                    0 to 37,
                    65_536 - 19 to 128,
                    65_536 - 500 to 140_000,
                    rawBytes.size - 64 to 200,
                    rawBytes.size to 32,
                )
                for ((off, len) in ranges) {
                    val out = ByteArray(len)
                    val n = zstd.readAt(off.toLong(), out, len)
                    val expectedEnd = minOf(off + len, rawBytes.size)
                    val expectedLen = (expectedEnd - off).coerceAtLeast(0)
                    assertEquals("offset=$off len=$len", expectedLen, n)
                    assertArrayEquals(
                        rawBytes.copyOfRange(minOf(off, rawBytes.size), expectedEnd),
                        out.copyOf(n),
                    )
                }

                // Direct ByteBuffer zero-copy path.
                val direct = ByteBuffer.allocateDirect(4096)
                val directRead = zstd.readAt(65_536L - 2048L, direct)
                assertEquals(4096, directRead)
                val directCopy = ByteArray(4096)
                direct.flip()
                direct.get(directCopy)
                assertArrayEquals(
                    rawBytes.copyOfRange(65_536 - 2048, 65_536 + 2048),
                    directCopy,
                )

                // Full sequential decompression into an output FD.
                val outPath = tempDir.resolve("decompressed.bin")
                val written = openPosixPfd(outPath, O_WRONLY or O_CREAT or O_TRUNC, 0x180).use {
                    zstd.decompressTo(it)
                }
                assertEquals(rawBytes.size.toLong(), written)
                assertArrayEquals(rawBytes, Files.readAllBytes(outPath))
            }

            // Closed reader rejects further reads with EBADF.
            val closedError = assertThrows(SeekableZstdReader.IoException::class.java) {
                reader.readAt(0L, ByteArray(16), 16)
            }
            assertEquals(EBADF, closedError.errno)
        } finally {
            Files.walk(tempDir).sorted(Comparator.reverseOrder()).forEach {
                Files.deleteIfExists(it)
            }
        }
    }

    @Test
    fun rejectsCorruptedArchiveAndInvalidArguments() {
        val tempDir = Files.createTempDirectory("seekable-zstd-corrupt-")
        try {
            val badPath = tempDir.resolve("bad.zst")
            Files.write(badPath, ByteArray(128) { 0x11 })
            openPosixPfd(badPath, O_RDONLY).use { pfd ->
                val error = assertThrows(SeekableZstdReader.IoException::class.java) {
                    SeekableZstdReader.open(pfd, 0L, 128L)
                }
                assertTrue(error.errno != 0)
                assertThrows(IllegalArgumentException::class.java) {
                    SeekableZstdReader.open(pfd, -1L, 128L)
                }
                assertThrows(IllegalArgumentException::class.java) {
                    SeekableZstdReader.open(pfd, 0L, 128L, cacheFrames = 0)
                }
            }
        } finally {
            Files.walk(tempDir).sorted(Comparator.reverseOrder()).forEach {
                Files.deleteIfExists(it)
            }
        }
    }

    private companion object {
        const val O_RDONLY = 0
        const val O_WRONLY = 1
        const val O_CREAT = 0x40
        const val O_TRUNC = 0x200
        const val EBADF = 9
    }
}
