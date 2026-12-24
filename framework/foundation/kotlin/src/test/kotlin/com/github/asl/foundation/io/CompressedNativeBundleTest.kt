package com.github.asl.foundation.io

import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.nio.file.attribute.PosixFilePermission
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class CompressedNativeBundleTest {
    private fun writeReadOnly(dir: File, name: String, content: String) {
        val target = File(dir, name)
        target.writeText(content)
        Files.setPosixFilePermissions(target.toPath(), setOf(PosixFilePermission.OWNER_READ))
    }

    private fun assertMode0400(file: File) {
        assertEquals(
            setOf(PosixFilePermission.OWNER_READ),
            Files.getPosixFilePermissions(file.toPath()),
        )
    }

    @Test
    fun extractsOnceSkipsOnReadyAndRecoversFromMissingWritableOrEmptyFile() {
        val root = Files.createTempDirectory("compressed-bundle-test-").toFile()
        try {
            val extractCount = AtomicInteger(0)
            val extract: () -> File = {
                CompressedNativeBundle.extractIfNeeded(
                    rootDir = root,
                    bundleId = "qnn",
                    version = "2.53.0-ort2.9.0",
                    requiredFiles = listOf("libalpha.so", "libbeta.so"),
                ) { destDir ->
                    extractCount.incrementAndGet()
                    writeReadOnly(destDir, "libalpha.so", "alpha")
                    writeReadOnly(destDir, "libbeta.so", "beta")
                }
            }

            // First call extracts; second hits .ready fast path without re-extracting.
            val dir = extract()
            assertEquals(dir, extract())
            assertEquals(1, extractCount.get())

            // Missing file, writable file, and 0-byte file each invalidate fast path and recover.
            val alpha = File(dir, "libalpha.so")
            val beta = File(dir, "libbeta.so")

            assertTrue(alpha.delete())
            assertEquals(dir, extract())
            assertEquals(2, extractCount.get())
            assertMode0400(alpha)

            Files.setPosixFilePermissions(
                alpha.toPath(),
                setOf(PosixFilePermission.OWNER_READ, PosixFilePermission.OWNER_WRITE),
            )
            assertEquals(dir, extract())
            assertEquals(3, extractCount.get())
            assertMode0400(alpha)

            Files.setPosixFilePermissions(
                beta.toPath(),
                setOf(PosixFilePermission.OWNER_READ, PosixFilePermission.OWNER_WRITE),
            )
            beta.writeBytes(ByteArray(0))
            Files.setPosixFilePermissions(beta.toPath(), setOf(PosixFilePermission.OWNER_READ))
            assertEquals(dir, extract())
            assertEquals(4, extractCount.get())
            assertTrue(beta.length() > 0L)
            assertMode0400(beta)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun prunesStaleSiblingBeforeExtractAndClearsReadyOnFailure() {
        val root = Files.createTempDirectory("compressed-bundle-prune-").toFile()
        try {
            val oldVersionDir = File(File(root, "qnn"), "2.50.0").apply { mkdirs() }
            writeReadOnly(oldVersionDir, "libold.so", "stale")
            var oldDeletedBeforeExtract = false

            val dir = CompressedNativeBundle.extractIfNeeded(
                rootDir = root,
                bundleId = "qnn",
                version = "2.53.0-ort2.9.0",
                requiredFiles = listOf("libnew.so"),
            ) { destDir ->
                oldDeletedBeforeExtract = !oldVersionDir.exists()
                writeReadOnly(destDir, "libnew.so", "fresh")
            }
            assertTrue(oldDeletedBeforeExtract)
            assertFalse(oldVersionDir.exists())
            assertTrue(File(dir, ".ready").isFile)

            // Failed re-extraction after corruption must leave no stale .ready marker.
            assertTrue(File(dir, "libnew.so").delete())
            assertThrows(IOException::class.java) {
                val ignored = CompressedNativeBundle.extractIfNeeded(
                    rootDir = root,
                    bundleId = "qnn",
                    version = "2.53.0-ort2.9.0",
                    requiredFiles = listOf("libnew.so"),
                ) {
                    throw IOException("simulated failure")
                }
                assertTrue(ignored.exists())
            }
            assertFalse(File(dir, ".ready").exists())
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun concurrentExtractionsRunOnce() {
        val root = Files.createTempDirectory("compressed-bundle-conc-").toFile()
        val pool = Executors.newFixedThreadPool(4)
        try {
            val extractCount = AtomicInteger(0)
            val startGate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        startGate.await()
                        CompressedNativeBundle.extractIfNeeded(
                            rootDir = root,
                            bundleId = "qnn",
                            version = "2.53.0",
                            requiredFiles = listOf("liba.so"),
                        ) { destDir ->
                            extractCount.incrementAndGet()
                            writeReadOnly(destDir, "liba.so", "concurrent")
                        }
                    },
                )
            }
            startGate.countDown()
            assertEquals(1, tasks.map { it.get().canonicalPath }.toSet().size)
            assertEquals(1, extractCount.get())
        } finally {
            pool.shutdownNow()
            root.deleteRecursively()
        }
    }
}
