package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.io.AssetSliceTestFixtures.ZIP_DEFLATED
import com.github.asl.foundation.io.AssetSliceTestFixtures.ZipSpec
import com.github.asl.foundation.io.AssetSliceTestFixtures.makeErofsPayload
import com.github.asl.foundation.io.AssetSliceTestFixtures.wrapElf64Note
import com.github.asl.foundation.io.AssetSliceTestFixtures.writeZip
import java.io.File
import java.io.FileDescriptor
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption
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

class AssetSlicesTest {
    private class TrackingPfd : ParcelFileDescriptor(null) {
        val closed = AtomicBoolean(false)
        val dupCount = AtomicInteger(0)

        override fun getFileDescriptor(): FileDescriptor = FileDescriptor()

        override fun dup(): ParcelFileDescriptor {
            dupCount.incrementAndGet()
            return TrackingPfd()
        }

        override fun close() {
            closed.set(true)
        }
    }

    @Test
    fun logicalNameMappingIsBijectiveAndRejectsAmbiguousNames() {
        assertEquals("libasl.erofs.fonts.so", ApkErofsLocator.soFileName("fonts.erofs"))
        assertEquals(
            "lib/arm64-v8a/libasl.erofs.features.graphics.so",
            ApkErofsLocator.apkEntryName("features/graphics.erofs"),
        )
        assertEquals(
            "lib/arm64-v8a/libasl.erofs.a.b-1_2.c.so",
            ApkErofsLocator.apkEntryName("a/b-1_2/c.erofs"),
        )
        for (bad in listOf(
            "",
            ".erofs",
            "fonts.bin",
            "/fonts.erofs",
            "fonts.erofs/",
            "../fonts.erofs",
            "a/../b.erofs",
            "a//b.erofs",
            "a.b/c.erofs",
            "a/b.c.erofs",
            "a\\b.erofs",
            "has space.erofs",
            "bad\u0000.erofs",
        )) {
            assertThrows("Expected reject for '$bad'", IllegalArgumentException::class.java) {
                AssetSlices.validateImageName(bad)
            }
        }
    }

    @Test
    fun zipAndElfParserHandlesSigningBlockLfhPaddingFakeCommentDataDescriptorAndZip64() {
        val dir = Files.createTempDirectory("asset-slices-parser-").toFile()
        try {
            val erofsPayload = makeErofsPayload(16_384 * 2)
            val so4 = wrapElf64Note(erofsPayload, pAlign = 4L, prependDummyNote = true)
            val so8 = wrapElf64Note(erofsPayload, pAlign = 8L, prependDummyNote = true)

            // Fake EOCD signature buried in comment, APK Signing Block before CD, LFH-only padding,
            // and GP bit 3 (Data Descriptor) enabled.
            val fakeComment =
                "PK\u0005\u0006 fake eocd comment tail padding!".toByteArray(Charsets.US_ASCII)
            val apkPath = File(dir, "aligned.apk")
            val entryName = ApkErofsLocator.apkEntryName("features/graphics.erofs")
            writeZip(
                target = apkPath,
                entries = listOf(
                    ZipSpec("META-INF/stub.txt", "stub".encodeToByteArray()),
                    ZipSpec(
                        name = entryName,
                        payload = so4,
                        lfhExtraPad = 12_345,
                        gpFlags = 0x0008,
                    ),
                ),
                insertSigningBlock = true,
                comment = fakeComment,
                zip64 = false,
                alignStoredTo = 16_384,
            )

            val loc4 = ApkErofsLocator.locateApkPayload(apkPath, entryName)
            assertEquals(0L, (loc4.entryDataOffset + loc4.payloadOffset) % 16_384L)
            assertEquals(16_384L, loc4.payloadOffset)
            assertEquals(erofsPayload.size.toLong(), loc4.payloadSize)

            // ZIP64 EOCD locator + conditional 0x0001 extra field + p_align=8 note.
            val zip64Apk = File(dir, "zip64.apk")
            writeZip(
                target = zip64Apk,
                entries = listOf(ZipSpec(entryName, so8, forceZip64Extra = true)),
                insertSigningBlock = true,
                comment = ByteArray(0),
                zip64 = true,
            )
            val loc8 = ApkErofsLocator.locateApkPayload(zip64Apk, entryName)
            assertEquals(so8.size.toLong(), loc8.entrySize)
            assertEquals(16_384L, loc8.payloadOffset)
            assertEquals(erofsPayload.size.toLong(), loc8.payloadSize)

            // Encrypted entry (GP bit 0) and non-STORED (DEFLATED) entry are rejected explicitly.
            val encApk = File(dir, "encrypted.apk")
            writeZip(
                target = encApk,
                entries = listOf(ZipSpec(entryName, so4, gpFlags = 0x0001)),
                insertSigningBlock = false,
                comment = ByteArray(0),
                zip64 = false,
            )
            assertThrows(IOException::class.java) {
                ApkErofsLocator.locateApkPayload(encApk, entryName)
            }

            val deflatedApk = File(dir, "deflated.apk")
            writeZip(
                target = deflatedApk,
                entries = listOf(ZipSpec(entryName, so4, method = ZIP_DEFLATED)),
                insertSigningBlock = false,
                comment = ByteArray(0),
                zip64 = false,
            )
            assertThrows(IOException::class.java) {
                ApkErofsLocator.locateApkPayload(deflatedApk, entryName)
            }
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun apkIndexScansMultipleApksAndExtractsElfPayloadSlice() {
        val dir = Files.createTempDirectory("asset-slices-index-").toFile()
        try {
            val erofsPayload = makeErofsPayload(16_384 * 2)
            val soBytes = wrapElf64Note(erofsPayload, pAlign = 4L)
            val fontsEntry = ApkErofsLocator.apkEntryName("fonts.erofs")
            val graphicsEntry = ApkErofsLocator.apkEntryName("features/graphics.erofs")

            val baseApk = File(dir, "base.apk")
            val splitApk = File(dir, "split_graphics.apk")
            val missingApk = File(dir, "missing.apk")
            writeZip(baseApk, listOf(ZipSpec(fontsEntry, soBytes)), false, ByteArray(0), false)
            writeZip(
                splitApk,
                listOf(ZipSpec(graphicsEntry, soBytes), ZipSpec(fontsEntry, soBytes)),
                false,
                ByteArray(0),
                false,
            )

            // First APK wins on duplicate entry; non-existent paths are skipped cleanly.
            val index = AssetSlices.buildApkIndex(
                listOf(missingApk.path, baseApk.path, splitApk.path),
            )
            assertEquals(
                mapOf(fontsEntry to baseApk.path, graphicsEntry to splitApk.path),
                index,
            )

            // Direct ELF payload location & slice extraction match exact EROFS payload bytes.
            val soFile = File(dir, ApkErofsLocator.soFileName("fonts.erofs")).apply {
                writeBytes(soBytes)
            }
            val range = ApkErofsLocator.locateElfPayload(soFile)
            assertEquals(16_384L, range.offset)
            assertEquals(erofsPayload.size.toLong(), range.size)
            val extracted = File(dir, "extracted.erofs")
            FileChannel.open(soFile.toPath(), StandardOpenOption.READ).use { ch ->
                assertEquals(
                    range.size,
                    ApkErofsLocator.extractFileSlice(ch, range.offset, range.size, extracted, "so"),
                )
            }
            assertArrayEquals(erofsPayload, extracted.readBytes())
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun stageFileCachesPrunesRebuildsAndHandlesConcurrency() {
        val cacheRoot = Files.createTempDirectory("asset-slices-stage-").toFile()
        val executor = Executors.newFixedThreadPool(4)
        try {
            val staleDir = File(cacheRoot, "old-fingerprint").apply { mkdirs() }
            File(staleDir, "stale.asset").writeText("stale")

            val payload = ByteArray(16 * 1024) { idx -> (idx * 31).toByte() }
            val writes = AtomicInteger(0)
            val gate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                executor.submit(
                    Callable {
                        gate.await()
                        AssetSlices.stageFile(
                            cacheRoot = cacheRoot,
                            versionFingerprint = "apk-v1",
                            cacheKey = "fonts.erofs",
                            size = payload.size.toLong(),
                        ) { temp ->
                            writes.incrementAndGet()
                            temp.writeBytes(payload)
                            payload.size.toLong()
                        }
                    },
                )
            }
            gate.countDown()
            val files = tasks.map { it.get(5, TimeUnit.SECONDS) }
            assertEquals(1, files.map { it.canonicalPath }.toSet().size)
            assertArrayEquals(payload, files.first().readBytes())
            assertFalse(staleDir.exists())

            // Truncated file is rebuilt atomically.
            files.first().writeBytes(ByteArray(3))
            val before = writes.get()
            val rebuilt = AssetSlices.stageFile(
                cacheRoot = cacheRoot,
                versionFingerprint = "apk-v1",
                cacheKey = "fonts.erofs",
                size = payload.size.toLong(),
            ) { temp ->
                writes.incrementAndGet()
                temp.writeBytes(payload)
                payload.size.toLong()
            }
            assertEquals(before + 1, writes.get())
            assertArrayEquals(payload, rebuilt.readBytes())
            assertNotEquals(3, rebuilt.length().toInt())

            // Failed extract leaves no leftover temp file.
            assertThrows(IOException::class.java) {
                AssetSlices.stageFile(
                    cacheRoot = cacheRoot,
                    versionFingerprint = "apk-v1",
                    cacheKey = "broken.erofs",
                    size = 100L,
                ) { temp ->
                    temp.writeBytes(ByteArray(12))
                    12L
                }
            }
            val temps = File(cacheRoot, "apk-v1").listFiles { _, name -> name.endsWith(".tmp") }
            assertEquals(0, temps?.size ?: 0)
        } finally {
            executor.shutdownNow()
            cacheRoot.deleteRecursively()
        }
    }

    @Test
    fun poolDeduplicatesConcurrentCreatesEvictsFailuresAndClosesInFlight() {
        val executor = Executors.newFixedThreadPool(4)
        try {
            val pool = AssetSlices.Pool()
            val creates = AtomicInteger(0)
            val gate = CountDownLatch(1)
            val backing = TrackingPfd()
            val created = AssetSlice(backing, 16_384L, 32_768L)

            val tasks = (0 until 4).map {
                executor.submit(
                    Callable {
                        gate.await()
                        pool.dup("core.erofs") {
                            creates.incrementAndGet()
                            created
                        }
                    },
                )
            }
            gate.countDown()
            val results = tasks.map { it.get(5, TimeUnit.SECONDS) }
            assertEquals(1, creates.get())
            assertEquals(4, backing.dupCount.get())
            results.forEach {
                assertEquals(16_384L, it.offset)
                assertEquals(32_768L, it.length)
                it.close()
            }
            assertFalse(backing.closed.get())

            // Transient failure evicted for retry.
            val attempts = AtomicInteger(0)
            assertThrows(IOException::class.java) {
                pool.getOrOpen("retry.erofs") {
                    attempts.incrementAndGet()
                    throw IOException("transient failure")
                }
            }
            val recoveredPfd = TrackingPfd()
            val recovered = AssetSlice(recoveredPfd, 0L, 128L)
            assertSame(
                recovered,
                pool.getOrOpen("retry.erofs") {
                    attempts.incrementAndGet()
                    recovered
                },
            )
            assertEquals(2, attempts.get())

            pool.close()
            assertTrue(backing.closed.get())
            assertTrue(recoveredPfd.closed.get())
            assertThrows(IOException::class.java) {
                pool.getOrOpen("after-close.erofs") { AssetSlice(TrackingPfd(), 0L, 1L) }
            }

            // Close while opener is in flight closes late-created slice immediately.
            val racePool = AssetSlices.Pool()
            val entered = CountDownLatch(1)
            val release = CountDownLatch(1)
            val latePfd = TrackingPfd()
            val inFlight = executor.submit(
                Callable {
                    racePool.getOrOpen("inflight.erofs") {
                        entered.countDown()
                        assertTrue(release.await(5, TimeUnit.SECONDS))
                        AssetSlice(latePfd, 0L, 10L)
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
}
