package com.github.asl.foundation.io

import java.io.File
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ZstdBundlesTest {
    private class StubBundle(
        override val id: String,
        override val version: String,
        override val requiredFiles: Collection<String>,
    ) : ZstdBundle {
        override val assetPath: String = "$id.tar.zst"
    }

    @Test
    fun ensureReadyCachesReextractsOnTokenOrCorruptionRecoversAfterFailureAndPrunesOrphans() {
        val root = Files.createTempDirectory("zstd-bundles-test-").toFile()
        try {
            val staleVersion = File(File(root, "qnn"), "1.0").apply { mkdirs() }
            File(staleVersion, "libold.so").writeText("old")
            val orphanBundle = File(File(root, "removed-split"), "1.0").apply { mkdirs() }
            File(orphanBundle, "libgone.so").writeText("gone")
            val orphanLock = File(root, ".removed-split.lock").apply { writeText("") }

            val qnn = StubBundle("qnn", "2.0", listOf("liba.so"))
            val extracts = AtomicInteger(0)

            // First call extracts and prunes stale sibling version; second hits .ready fast path.
            val dir = requireNotNull(
                ZstdBundles.ensureReady(root, qnn, "2.0:stat-v1") { dest ->
                    extracts.incrementAndGet()
                    File(dest, "liba.so").writeText("v1")
                },
            )
            assertEquals(
                dir,
                ZstdBundles.ensureReady(root, qnn, "2.0:stat-v1") {
                    error("must hit ready fast path")
                },
            )
            assertEquals(1, extracts.get())
            assertFalse(staleVersion.exists())

            // Changed APK stat token re-extracts even with the same version string.
            assertEquals(
                dir,
                ZstdBundles.ensureReady(root, qnn, "2.0:stat-v2") { dest ->
                    extracts.incrementAndGet()
                    File(dest, "liba.so").writeText("v2")
                },
            )
            assertEquals(2, extracts.get())

            // Failure returns null without leaving .ready; next call recovers cleanly.
            val libFile = File(dir, "liba.so")
            libFile.writeBytes(ByteArray(0))
            assertNull(
                ZstdBundles.ensureReady(root, qnn, "2.0:stat-v2") {
                    throw IOException("simulated ENOSPC")
                },
            )
            assertFalse(File(dir, ".ready").exists())
            assertEquals(
                dir,
                ZstdBundles.ensureReady(root, qnn, "2.0:stat-v2") { dest ->
                    extracts.incrementAndGet()
                    File(dest, "liba.so").writeText("recovered")
                },
            )
            assertEquals(3, extracts.get())
            assertTrue(libFile.length() > 0L)

            // Orphan pruning removes uninstalled Split directories without deleting lock files.
            ZstdBundles.pruneOrphans(root, keepIds = setOf("qnn"))
            assertTrue(dir.isDirectory)
            assertFalse(orphanBundle.exists())
            assertTrue(orphanLock.exists())

            // Re-appearing bundle ID inside lock prevents deletion.
            val racingBundle = File(File(root, "racing-split"), "1.0").apply { mkdirs() }
            File(racingBundle, "lib.so").writeText("active")
            var checks = 0
            ZstdBundles.pruneOrphans(root) {
                checks++
                if (checks == 1) setOf("qnn") else setOf("qnn", "racing-split")
            }
            assertTrue(racingBundle.isDirectory)

            // Active file lock held by another process/channel causes pruneOrphans to skip.
            val lockedBundle = File(File(root, "locked-split"), "1.0").apply { mkdirs() }
            File(lockedBundle, "lib.so").writeText("busy")
            val lockedFile = File(root, ".locked-split.lock")
            FileChannel.open(
                lockedFile.toPath(),
                StandardOpenOption.CREATE,
                StandardOpenOption.WRITE,
            ).use { ch ->
                ch.lock().use {
                    ZstdBundles.pruneOrphans(root, keepIds = setOf("qnn"))
                }
            }
            assertTrue(lockedBundle.isDirectory)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun concurrentEnsureReadyExtractsOnce() {
        val root = Files.createTempDirectory("zstd-bundles-conc-").toFile()
        val pool = Executors.newFixedThreadPool(4)
        try {
            val bundle = StubBundle("qnn", "2.0", listOf("liba.so"))
            val extracts = AtomicInteger(0)
            val gate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        gate.await()
                        ZstdBundles.ensureReady(root, bundle, "2.0:stat") { dest ->
                            extracts.incrementAndGet()
                            File(dest, "liba.so").writeText("concurrent")
                        }
                    },
                )
            }
            gate.countDown()
            assertEquals(1, tasks.map { requireNotNull(it.get()).canonicalPath }.toSet().size)
            assertEquals(1, extracts.get())
        } finally {
            pool.shutdownNow()
            root.deleteRecursively()
        }
    }
}
