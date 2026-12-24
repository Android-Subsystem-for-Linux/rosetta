package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class ProxyAssetFdsTest {
    private class TrackingPfd : ParcelFileDescriptor(null) {
        val closed = AtomicBoolean(false)

        override fun close() {
            closed.set(true)
        }
    }

    @Test
    fun stageFileCachesRebuildsOnMismatchPrunesStaleAndIsolatesSubdirsAndArchives() {
        val cacheDir = Files.createTempDirectory("proxy-asset-fds-test-").toFile()
        try {
            val assetRoot = File(cacheDir, "asset-fd")
            val erofsRoot = File(cacheDir, "erofs-entry-fd")

            // Stale version directory in erofsRoot should be pruned once current version stages.
            val staleDir = File(erofsRoot, "old-fingerprint").apply { mkdirs() }
            File(staleDir, "stale.asset").writeText("stale")

            val payloadA = "archive-a-font-payload".encodeToByteArray()
            val payloadB = "archive-b-different-payload".encodeToByteArray()
            val writes = AtomicInteger(0)

            // First stage writes and prunes stale version; second hits cache fast path.
            val fileA1 = ProxyAssetFds.stageFile(
                cacheRoot = erofsRoot,
                versionFingerprint = "apk-v1",
                cacheKey = "fonts.erofs\u0000sans/regular.ttf",
                size = payloadA.size.toLong(),
            ) { temp ->
                writes.incrementAndGet()
                temp.writeBytes(payloadA)
                payloadA.size.toLong()
            }
            val fileA2 = ProxyAssetFds.stageFile(
                cacheRoot = erofsRoot,
                versionFingerprint = "apk-v1",
                cacheKey = "fonts.erofs\u0000sans/regular.ttf",
                size = payloadA.size.toLong(),
            ) {
                error("must hit staged file cache")
            }
            assertEquals(fileA1, fileA2)
            assertEquals(1, writes.get())
            assertArrayEquals(payloadA, fileA1.readBytes())
            assertFalse(staleDir.exists())

            // Same entry path in a different archive uses a distinct cache file.
            val fileB = ProxyAssetFds.stageFile(
                cacheRoot = erofsRoot,
                versionFingerprint = "apk-v1",
                cacheKey = "other.erofs\u0000sans/regular.ttf",
                size = payloadB.size.toLong(),
            ) { temp ->
                writes.incrementAndGet()
                temp.writeBytes(payloadB)
                payloadB.size.toLong()
            }
            assertNotEquals(fileA1, fileB)
            assertArrayEquals(payloadB, fileB.readBytes())
            assertEquals(2, writes.get())

            // Truncated/corrupted cached file is rebuilt atomically.
            fileA1.writeBytes(ByteArray(3))
            val rebuilt = ProxyAssetFds.stageFile(
                cacheRoot = erofsRoot,
                versionFingerprint = "apk-v1",
                cacheKey = "fonts.erofs\u0000sans/regular.ttf",
                size = payloadA.size.toLong(),
            ) { temp ->
                writes.incrementAndGet()
                temp.writeBytes(payloadA)
                payloadA.size.toLong()
            }
            assertEquals(3, writes.get())
            assertArrayEquals(payloadA, rebuilt.readBytes())

            // Failed extract cleans up temp file and leaves no partial target.
            assertThrows(IOException::class.java) {
                ProxyAssetFds.stageFile(
                    cacheRoot = erofsRoot,
                    versionFingerprint = "apk-v1",
                    cacheKey = "fonts.erofs\u0000broken.ttf",
                    size = 100L,
                ) { temp ->
                    temp.writeBytes(ByteArray(12))
                    12L
                }
            }
            val leftoverTemps = File(erofsRoot, "apk-v1").listFiles { _, name ->
                name.endsWith(".tmp")
            }.orEmpty()
            assertEquals(0, leftoverTemps.size)

            // Reclaiming asset-fd staging leaves erofs-entry-fd untouched.
            val assetFile = ProxyAssetFds.stageFile(
                cacheRoot = assetRoot,
                versionFingerprint = "apk-v1",
                cacheKey = "core.erofs",
                size = 4L,
            ) { temp ->
                temp.writeBytes(byteArrayOf(1, 2, 3, 4))
                4L
            }
            assertTrue(assetFile.isFile)
            ProxyAssetFds.reclaimStaging(assetRoot)
            assertFalse(assetRoot.exists())
            assertTrue(rebuilt.isFile)
            assertTrue(fileB.isFile)
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    @Test
    fun concurrentStageFileReplacesAtomicallyWithoutTempCollisions() {
        val cacheRoot = Files.createTempDirectory("proxy-asset-fds-conc-").toFile()
        val pool = Executors.newFixedThreadPool(4)
        try {
            val payload = ByteArray(16 * 1024) { idx -> (idx * 31).toByte() }
            val gate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        gate.await()
                        ProxyAssetFds.stageFile(
                            cacheRoot = cacheRoot,
                            versionFingerprint = "apk-conc",
                            cacheKey = "fonts.erofs\u0000concurrent.ttf",
                            size = payload.size.toLong(),
                        ) { temp ->
                            temp.writeBytes(payload)
                            payload.size.toLong()
                        }
                    },
                )
            }
            gate.countDown()
            val files = tasks.map { it.get() }
            assertEquals(1, files.map { it.canonicalPath }.toSet().size)
            assertArrayEquals(payload, files.first().readBytes())
            val leftoverTemps = File(cacheRoot, "apk-conc").listFiles { _, name ->
                name.endsWith(".tmp")
            }.orEmpty()
            assertEquals(0, leftoverTemps.size)
        } finally {
            pool.shutdownNow()
            cacheRoot.deleteRecursively()
        }
    }

    @Test
    fun poolDeduplicatesConcurrentCreatesEvictsFailuresAndClosesOnShutdown() {
        val executor = Executors.newFixedThreadPool(4)
        try {
            val pool = ProxyAssetFds.Pool()
            val creates = AtomicInteger(0)
            val gate = CountDownLatch(1)
            val created = TrackingPfd()

            val tasks = (0 until 4).map {
                executor.submit(
                    Callable {
                        gate.await()
                        pool.getOrOpen("core.erofs") {
                            creates.incrementAndGet()
                            created
                        }
                    },
                )
            }
            gate.countDown()
            val results = tasks.map { it.get(5, TimeUnit.SECONDS) }
            assertEquals(1, creates.get())
            results.forEach { assertSame(created, it) }
            assertFalse(created.closed.get())

            // Transient failure is evicted so the next caller retries cleanly.
            val attempts = AtomicInteger(0)
            assertThrows(IOException::class.java) {
                pool.getOrOpen("retry.erofs") {
                    attempts.incrementAndGet()
                    throw IOException("transient failure")
                }
            }
            val recovered = TrackingPfd()
            assertSame(
                recovered,
                pool.getOrOpen("retry.erofs") {
                    attempts.incrementAndGet()
                    recovered
                },
            )
            assertEquals(2, attempts.get())

            // Closing the pool closes published FDs and rejects subsequent opens.
            pool.close()
            assertTrue(created.closed.get())
            assertTrue(recovered.closed.get())
            assertThrows(IOException::class.java) {
                pool.getOrOpen("after-close.erofs") { TrackingPfd() }
            }

            // Closing while a create is in flight closes the late-created FD immediately.
            val racePool = ProxyAssetFds.Pool()
            val entered = CountDownLatch(1)
            val release = CountDownLatch(1)
            val latePfd = TrackingPfd()
            val inFlight = executor.submit(
                Callable {
                    racePool.getOrOpen("inflight.erofs") {
                        entered.countDown()
                        assertTrue(release.await(5, TimeUnit.SECONDS))
                        latePfd
                    }
                },
            )
            assertTrue(entered.await(5, TimeUnit.SECONDS))
            racePool.close()
            release.countDown()
            val thrown = assertThrows(Exception::class.java) { inFlight.get(5, TimeUnit.SECONDS) }
            assertTrue(thrown.cause is IOException)
            assertTrue(latePfd.closed.get())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun validateAssetNameAcceptsRelativePathsAndRejectsTraversal() {
        ProxyAssetFds.validateAssetName("core.erofs")
        ProxyAssetFds.validateAssetName("features/display.erofs")
        for (invalid in listOf("", "/", "../core.erofs", "a//b", "./core.erofs", "a/b\u0000c")) {
            assertThrows("Expected rejection for $invalid", IllegalArgumentException::class.java) {
                ProxyAssetFds.validateAssetName(invalid)
            }
        }
    }
}
