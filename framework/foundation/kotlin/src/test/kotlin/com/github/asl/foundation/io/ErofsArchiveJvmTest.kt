package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.NativeErofsArchive
import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.FileNotFoundException
import java.io.RandomAccessFile
import java.nio.ByteBuffer
import java.nio.file.Files
import java.nio.file.Path
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * End-to-end host Linux JVM test covering `erofs_image` -> `libasl.foundation.jni.so` (`erofs-rs`)
 * -> [ErofsArchive].
 */
class ErofsArchiveJvmTest {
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

    private fun readBufferBytes(buf: ByteBuffer): ByteArray {
        val dup = buf.duplicate()
        val out = ByteArray(dup.remaining())
        dup.get(out)
        return out
    }

    private fun openPosixPfd(path: Path): RawFdPfd =
        RawFdPfd(posix.open(path.toString(), O_RDONLY, 0))

    @Test
    fun readsSlicedErofsDirectoryEntriesStreamsAndSymlinks() {
        val smallPath = Path.of(requireNotNull(System.getProperty("asl.erofs.small")))
        val largePath = Path.of(requireNotNull(System.getProperty("asl.erofs.large")))
        val imgPath = Path.of(requireNotNull(System.getProperty("asl.erofs.img")))
        val smallExpected = Files.readAllBytes(smallPath)
        val largeExpected = Files.readAllBytes(largePath)
        val erofsBytes = Files.readAllBytes(imgPath)

        val tempDir = Files.createTempDirectory("erofs-archive-jvm-")
        try {
            // Embed the raw .erofs inside a synthetic container at a non-page-aligned offset.
            val prefixLen = 4096 + 92
            val containerPath = tempDir.resolve("container.apk")
            val container = ByteArray(prefixLen + erofsBytes.size + 256) { 0x5A }
            System.arraycopy(erofsBytes, 0, container, prefixLen, erofsBytes.size)
            Files.write(containerPath, container)

            val archive = openPosixPfd(containerPath).use { src ->
                ErofsArchive.open(
                    source = src,
                    startOffset = prefixLen.toLong(),
                    length = erofsBytes.size.toLong(),
                    archiveId = "fixture.erofs",
                )
            }
            archive.use { erofs ->
                assertTrue(erofs.exists("small.txt"))
                assertTrue(erofs.exists("nested/deep/note.txt"))
                assertTrue(erofs.exists("links/to_small"))
                assertFalse(erofs.exists("missing.txt"))
                assertFalse(erofs.exists("small.txt/child"))

                val rootEntries = erofs.listDir("/")
                assertEquals(
                    listOf("empty.bin", "large.bin", "links", "nested", "small.txt"),
                    rootEntries.map { it.name },
                )
                assertEquals(ErofsArchive.EntryType.DIRECTORY, erofs.stat("nested").type)
                assertEquals(largeExpected.size.toLong(), erofs.stat("large.bin").size)

                // Stream inline small file, empty file, large multi-block file, and symlink target.
                assertArrayEquals(
                    smallExpected,
                    erofs.openEntryStream("small.txt").use { it.readBytes() },
                )
                assertArrayEquals(
                    smallExpected,
                    erofs.openEntryStream("links/to_small").use { it.readBytes() },
                )
                assertArrayEquals(
                    ByteArray(0),
                    erofs.openEntryStream("empty.bin").use { it.readBytes() },
                )
                assertArrayEquals(
                    largeExpected,
                    erofs.openEntryStream("large.bin").use { it.readBytes() },
                )

                // Direct read-only ByteBuffer fallback when source.fileDescriptor is null.
                val fallbackSmall = erofs.mapEntryByteBuffer("small.txt")
                assertTrue(fallbackSmall.isDirect)
                assertTrue(fallbackSmall.isReadOnly)
                assertArrayEquals(smallExpected, readBufferBytes(fallbackSmall))
                val fallbackLarge = erofs.mapEntryByteBuffer("large.bin")
                assertTrue(fallbackLarge.isDirect)
                assertArrayEquals(largeExpected, readBufferBytes(fallbackLarge))
                val fallbackEmpty = erofs.mapEntryByteBuffer("empty.bin")
                assertTrue(fallbackEmpty.isDirect)
                assertEquals(0, fallbackEmpty.remaining())

                // Partial read + skip + single-byte read.
                erofs.openEntryStream("large.bin").use { stream ->
                    assertEquals(largeExpected.size, stream.available())
                    val skipped = stream.skip(70_000L)
                    assertEquals(70_000L, skipped)
                    val first = stream.read()
                    assertEquals(largeExpected[70_000].toInt() and 0xFF, first)
                    val tail = ByteArray(1024)
                    val n = stream.read(tail)
                    assertEquals(1024, n)
                    assertArrayEquals(largeExpected.copyOfRange(70_001, 71_025), tail)
                }

                // Error classification.
                assertThrows(FileNotFoundException::class.java) {
                    erofs.openEntryStream("no-such-file")
                }
                assertThrows(FileNotFoundException::class.java) {
                    erofs.openEntryStream("links/dangling")
                }
                val notAFile = assertThrows(ErofsArchive.IoException::class.java) {
                    erofs.openEntryStream("nested")
                }
                assertEquals(EISDIR, notAFile.errno)
                val notADir = assertThrows(ErofsArchive.IoException::class.java) {
                    erofs.listDir("small.txt")
                }
                assertEquals(ENOTDIR, notADir.errno)
                val loopErr = assertThrows(ErofsArchive.IoException::class.java) {
                    erofs.openEntryStream("links/loop_a")
                }
                assertEquals(EIO, loopErr.errno)
            }

            // Closed archive rejects further operations with EBADF.
            val closedErr = assertThrows(ErofsArchive.IoException::class.java) {
                archive.stat("small.txt")
            }
            assertEquals(EBADF, closedErr.errno)

            // Verify UniFFI NativeErofsFile.flatExtent() matches exact host-file offsets for
            // FLAT_PLAIN and single-block FLAT_INLINE, and returns null for 0-byte files.
            openPosixPfd(containerPath).use { src ->
                NativeErofsArchive.openFdSlice(
                    src.fd,
                    prefixLen.toLong().toULong(),
                    erofsBytes.size.toLong().toULong(),
                ).use { native ->
                    RandomAccessFile(containerPath.toFile(), "r").use { raf ->
                        val smallExt = native.openFile("small.txt").use {
                            requireNotNull(it.flatExtent())
                        }
                        assertEquals(smallExpected.size.toLong(), smallExt.length.toLong())
                        val smallSlice = ByteArray(smallExt.length.toInt())
                        raf.seek(smallExt.offset.toLong())
                        raf.readFully(smallSlice)
                        assertArrayEquals(smallExpected, smallSlice)

                        val largeExt = native.openFile("large.bin").use {
                            requireNotNull(it.flatExtent())
                        }
                        assertEquals(largeExpected.size.toLong(), largeExt.length.toLong())
                        val largeSlice = ByteArray(largeExt.length.toInt())
                        raf.seek(largeExt.offset.toLong())
                        raf.readFully(largeSlice)
                        assertArrayEquals(largeExpected, largeSlice)

                        native.openFile("empty.bin").use {
                            assertEquals(null, it.flatExtent())
                        }
                    }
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
        const val EIO = 5
        const val EBADF = 9
        const val ENOTDIR = 20
        const val EISDIR = 21
    }
}
