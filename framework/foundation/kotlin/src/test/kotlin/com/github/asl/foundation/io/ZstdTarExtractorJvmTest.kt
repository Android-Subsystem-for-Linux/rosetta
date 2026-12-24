package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import java.io.IOException
import java.nio.file.Files
import java.nio.file.Path
import java.nio.file.attribute.PosixFilePermission
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * End-to-end host Linux JVM test covering `@zstd//:zstd_cli --long=25` ->
 * `libasl.foundation.jni.so` + `libzstd.so` -> [ZstdTarExtractor].
 */
class ZstdTarExtractorJvmTest {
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

    @Test
    fun extractsAllOrFilteredMembersFromSlicedLongWindowArchive() {
        val archiveBytes =
            Files.readAllBytes(Path.of(requireNotNull(System.getProperty("asl.zstdtar.archive"))))
        val alphaExpected =
            Files.readAllBytes(Path.of(requireNotNull(System.getProperty("asl.zstdtar.alpha"))))
        val betaExpected =
            Files.readAllBytes(Path.of(requireNotNull(System.getProperty("asl.zstdtar.beta"))))

        val tempDir = Files.createTempDirectory("zstd-tar-jvm-")
        try {
            val prefixLen = 4096 + 31
            val containerPath = tempDir.resolve("container.apk")
            val container = ByteArray(prefixLen + archiveBytes.size + 128) { 0xAB.toByte() }
            System.arraycopy(archiveBytes, 0, container, prefixLen, archiveBytes.size)
            Files.write(containerPath, container)

            val allDir = tempDir.resolve("all").toFile()
            RawFdPfd(posix.open(containerPath.toString(), O_RDONLY, 0)).use { src ->
                val names = ZstdTarExtractor.extract(
                    source = src,
                    startOffset = prefixLen.toLong(),
                    length = archiveBytes.size.toLong(),
                    destDir = allDir,
                )
                assertEquals(listOf("alpha.bin", "beta.bin"), names)
            }
            assertArrayEquals(alphaExpected, allDir.resolve("alpha.bin").readBytes())
            assertArrayEquals(betaExpected, allDir.resolve("beta.bin").readBytes())

            // Filtered + read-only extraction discards alpha.bin in-stream and writes 0400 beta.bin.
            val filteredDir = tempDir.resolve("filtered").toFile()
            RawFdPfd(posix.open(containerPath.toString(), O_RDONLY, 0)).use { src ->
                val names = ZstdTarExtractor.extract(
                    source = src,
                    startOffset = prefixLen.toLong(),
                    length = archiveBytes.size.toLong(),
                    destDir = filteredDir,
                    allowedNames = setOf("beta.bin"),
                    readOnly = true,
                )
                assertEquals(listOf("beta.bin"), names)
            }
            assertFalse(filteredDir.resolve("alpha.bin").exists())
            val betaOut = filteredDir.resolve("beta.bin")
            assertEquals(
                setOf(PosixFilePermission.OWNER_READ),
                Files.getPosixFilePermissions(betaOut.toPath()),
            )
            assertArrayEquals(betaExpected, betaOut.readBytes())

            // Truncated slice fails cleanly without leaving temporary files behind.
            val badDir = tempDir.resolve("truncated").toFile()
            assertThrows(IOException::class.java) {
                RawFdPfd(posix.open(containerPath.toString(), O_RDONLY, 0)).use { src ->
                    ZstdTarExtractor.extract(
                        source = src,
                        startOffset = prefixLen.toLong(),
                        length = (archiveBytes.size / 2).toLong(),
                        destDir = badDir,
                    )
                }
            }
            assertTrue(badDir.listFiles().orEmpty().none { it.name.contains(".tmp.") })
        } finally {
            tempDir.toFile().deleteRecursively()
        }
    }

    private companion object {
        const val O_RDONLY = 0
    }
}
