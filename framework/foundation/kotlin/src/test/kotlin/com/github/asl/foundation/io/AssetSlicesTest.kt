package com.github.asl.foundation.io

import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ApplicationInfo
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.OsConstants
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileDescriptor
import java.io.FileNotFoundException
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.zip.CRC32
import java.util.zip.Deflater
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class AssetSlicesTest {
    private class TrackingPfd(val backingFile: File? = null) : ParcelFileDescriptor(null) {
        val closed = AtomicBoolean(false)
        val dupCount = AtomicInteger(0)

        override fun getFileDescriptor(): FileDescriptor = FileDescriptor()

        override fun dup(): ParcelFileDescriptor {
            dupCount.incrementAndGet()
            return TrackingPfd(backingFile)
        }

        override fun close() {
            closed.set(true)
        }
    }

    private class TestContext(private val appInfo: ApplicationInfo, private val dir: File) :
        ContextWrapper(null) {
        override fun getApplicationContext(): Context = this

        override fun getApplicationInfo(): ApplicationInfo = appInfo

        override fun getCacheDir(): File = dir
    }

    private class ZipSpec(
        val name: String,
        val payload: ByteArray,
        val method: Int = ApkErofsLocator.ZIP_STORED,
        val lfhExtraPad: Int = 0,
        val gpFlags: Int = 0,
        val forceZip64Extra: Boolean = false,
    )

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
            val fakeComment = ByteArray(40).also {
                ByteBuffer.wrap(it).order(ByteOrder.LITTLE_ENDIAN).putInt(0, 0x06054b50)
            }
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

            FileChannel.open(apkPath.toPath(), StandardOpenOption.READ).use { ch ->
                val info = requireNotNull(ApkErofsLocator.findZipEntry(ch, ch.size(), entryName))
                assertEquals(ApkErofsLocator.ZIP_STORED, info.method)
                assertEquals(0L, (info.dataOffset + 16_384L) % 16_384L)
                val parsed = ApkErofsLocator.parseErofsElfNote(ch, info.dataOffset, info.uncompSize)
                assertEquals(16_384L, parsed.offset)
                assertEquals(erofsPayload.size.toLong(), parsed.size)
            }

            // ZIP64 EOCD locator + conditional 0x0001 extra field + p_align=8 note.
            val zip64Apk = File(dir, "zip64.apk")
            writeZip(
                target = zip64Apk,
                entries = listOf(ZipSpec(entryName, so8, forceZip64Extra = true)),
                insertSigningBlock = true,
                comment = ByteArray(0),
                zip64 = true,
            )
            FileChannel.open(zip64Apk.toPath(), StandardOpenOption.READ).use { ch ->
                val info = requireNotNull(ApkErofsLocator.findZipEntry(ch, ch.size(), entryName))
                assertEquals(so8.size.toLong(), info.uncompSize)
                val parsed = ApkErofsLocator.parseErofsElfNote(ch, info.dataOffset, info.uncompSize)
                assertEquals(16_384L, parsed.offset)
                assertEquals(erofsPayload.size.toLong(), parsed.size)
            }

            // Encrypted entry (GP bit 0) is rejected explicitly.
            val encApk = File(dir, "encrypted.apk")
            writeZip(
                target = encApk,
                entries = listOf(ZipSpec(entryName, so4, gpFlags = 0x0001)),
                insertSigningBlock = false,
                comment = ByteArray(0),
                zip64 = false,
            )
            FileChannel.open(encApk.toPath(), StandardOpenOption.READ).use { ch ->
                assertThrows(IOException::class.java) {
                    ApkErofsLocator.findZipEntry(ch, ch.size(), entryName)
                }
            }
        } finally {
            dir.deleteRecursively()
        }
    }

    @Test
    fun resolverCoversNativeLibDirectAlignedFallbackDeflatedAndIsolation() {
        val dir = Files.createTempDirectory("asset-slices-resolver-").toFile()
        try {
            val cacheDir = File(dir, "cache")
            val emptyLibDir = File(dir, "no-libs").apply { mkdirs() }
            val erofsPayload = makeErofsPayload(16_384 * 2)
            val soBytes = wrapElf64Note(erofsPayload, pAlign = 4L)
            val entryName = ApkErofsLocator.apkEntryName("fonts.erofs")
            val soName = ApkErofsLocator.soFileName("fonts.erofs")

            // Seed stale staging under both new and legacy cache directories.
            val legacyDir = File(cacheDir, "erofs-entry-fd/old").apply { mkdirs() }
            File(legacyDir, "old.asset").writeText("legacy")
            val newScopeDir = File(File(cacheDir, "asset-fd"), AssetSlices.sha256Hex("fonts.erofs"))
                .apply { mkdirs() }
            File(newScopeDir, "stale").writeText("stale")

            // (1) nativeLibraryDir direct fast path reclaims both staging dirs.
            val nativeLibDir = File(dir, "lib/arm64-v8a").apply { mkdirs() }
            val extractedSo = File(nativeLibDir, soName).apply { writeBytes(soBytes) }
            val probeOffsets = ArrayList<Long>()
            val resolver = AssetSlices.Resolver(
                isProcessApplication = { false },
                liveAppInfoProvider = { error("must not query liveAppInfo for isolated wrapper") },
                pageSizeProvider = { 16_384L },
                mmapProbe = { _, offset, _, _ -> probeOffsets.add(offset) },
                statFingerprintProvider = { f, _ -> "fp:${f.length()}:${f.lastModified()}" },
                openPfd = { f -> TrackingPfd(f) },
            )
            val nativeCtx = TestContext(
                ApplicationInfo().apply { nativeLibraryDir = nativeLibDir.path },
                cacheDir,
            )
            resolver.openErofsSlice(nativeCtx, "fonts.erofs", "asset-fd", true).use { slice ->
                assertEquals(16_384L, slice.offset)
                assertEquals(erofsPayload.size.toLong(), slice.length)
                assertEquals(extractedSo.path, (slice.fd as TrackingPfd).backingFile?.path)
            }
            assertEquals(listOf(16_384L), probeOffsets)
            assertFalse(legacyDir.exists())
            assertFalse(newScopeDir.exists())

            // (2) Aligned ZIP_STORED APK probes mmap AT sliceOffset (not 0) and returns direct slice.
            val alignedApk = File(dir, "aligned.apk")
            writeZip(
                target = alignedApk,
                entries = listOf(ZipSpec(entryName, soBytes, lfhExtraPad = 111)),
                insertSigningBlock = true,
                comment = ByteArray(0),
                zip64 = false,
                alignStoredTo = 16_384,
            )
            val apkCtx = TestContext(
                ApplicationInfo().apply {
                    nativeLibraryDir = emptyLibDir.path
                    sourceDir = alignedApk.path
                },
                cacheDir,
            )
            probeOffsets.clear()
            val alignedLoc = resolver.locateErofsSlice(apkCtx, "fonts.erofs", "asset-fd")
            assertEquals(alignedApk.path, alignedLoc.path)
            assertEquals(0L, alignedLoc.offset % 16_384L)
            assertTrue(alignedLoc.offset > 0L)
            assertEquals(erofsPayload.size.toLong(), alignedLoc.length)
            assertEquals(listOf(alignedLoc.offset), probeOffsets)

            // (3) MAP_SHARED rejection stages raw EROFS payload only at offset 0.
            val rejectingResolver = AssetSlices.Resolver(
                isProcessApplication = { false },
                liveAppInfoProvider = { null },
                pageSizeProvider = { 16_384L },
                mmapProbe = { _, _, _, _ -> throw ErrnoException("mmap", OsConstants.EACCES) },
                statFingerprintProvider = { f, _ -> "fp:${f.length()}:${f.lastModified()}" },
                openPfd = { f -> TrackingPfd(f) },
            )
            val stagedFromReject =
                rejectingResolver.locateErofsSlice(apkCtx, "fonts.erofs", "asset-fd")
            assertEquals(0L, stagedFromReject.offset)
            assertEquals(erofsPayload.size.toLong(), stagedFromReject.length)
            assertArrayEquals(erofsPayload, File(stagedFromReject.path).readBytes())

            // (4) DEFLATED APK inflates via ZipFile and strips ELF64 header into cache.
            val deflatedApk = File(dir, "deflated.apk")
            writeZip(
                target = deflatedApk,
                entries = listOf(
                    ZipSpec(entryName, soBytes, method = ApkErofsLocator.ZIP_DEFLATED),
                ),
                insertSigningBlock = false,
                comment = ByteArray(0),
                zip64 = false,
            )
            val deflatedCtx = TestContext(
                ApplicationInfo().apply {
                    nativeLibraryDir = emptyLibDir.path
                    sourceDir = deflatedApk.path
                },
                cacheDir,
            )
            val deflatedLoc = resolver.locateErofsSlice(deflatedCtx, "fonts.erofs", "asset-fd")
            assertEquals(0L, deflatedLoc.offset)
            assertEquals(erofsPayload.size.toLong(), deflatedLoc.length)
            assertArrayEquals(erofsPayload, File(deflatedLoc.path).readBytes())

            // (5) Process-app cache retries liveAppInfo once on miss and on ENOENT.
            val splitApk = File(dir, "split_graphics.apk")
            val graphicsEntry = ApkErofsLocator.apkEntryName("features/graphics.erofs")
            writeZip(
                target = splitApk,
                entries = listOf(ZipSpec(graphicsEntry, soBytes)),
                insertSigningBlock = false,
                comment = ByteArray(0),
                zip64 = false,
                alignStoredTo = 16_384,
            )
            val liveQueries = AtomicInteger(0)
            val staleInfo = ApplicationInfo().apply {
                nativeLibraryDir = emptyLibDir.path
                sourceDir = alignedApk.path
            }
            val freshInfo = ApplicationInfo().apply {
                nativeLibraryDir = emptyLibDir.path
                sourceDir = alignedApk.path
                splitSourceDirs = arrayOf(splitApk.path)
            }
            val processResolver = AssetSlices.Resolver(
                isProcessApplication = { true },
                liveAppInfoProvider = {
                    liveQueries.incrementAndGet()
                    freshInfo
                },
                pageSizeProvider = { 16_384L },
                mmapProbe = { _, _, _, _ -> },
                statFingerprintProvider = { f, _ -> "fp:${f.length()}" },
                openPfd = { f -> TrackingPfd(f) },
            )
            val procCtx = TestContext(staleInfo, cacheDir)
            val loc =
                processResolver.locateErofsSlice(procCtx, "features/graphics.erofs", "asset-fd")
            assertEquals(splitApk.path, loc.path)
            assertEquals(1, liveQueries.get())
            assertThrows(FileNotFoundException::class.java) {
                processResolver.locateErofsSlice(procCtx, "features/missing.erofs", "asset-fd")
            }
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

    private fun makeErofsPayload(size: Int): ByteArray {
        val bytes = ByteArray(size) { i -> ((i * 73) and 0xFF).toByte() }
        ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN).putInt(1024, 0xe0f5e1e2.toInt())
        bytes[1024 + 12] = 14
        return bytes
    }

    private fun wrapElf64Note(
        payload: ByteArray,
        pAlign: Long,
        prependDummyNote: Boolean = false,
    ): ByteArray {
        val notes = ByteArrayOutputStream()

        fun writeNote(name: ByteArray, type: Int, desc: ByteArray) {
            val hdr = ByteBuffer.allocate(12).order(ByteOrder.LITTLE_ENDIAN)
            hdr.putInt(name.size)
            hdr.putInt(desc.size)
            hdr.putInt(type)
            notes.write(hdr.array())
            notes.write(name)
            val namePad = alignPad(name.size, pAlign.toInt())
            notes.write(ByteArray(namePad))
            notes.write(desc)
            val descPad = alignPad(desc.size, pAlign.toInt())
            notes.write(ByteArray(descPad))
        }
        if (prependDummyNote) {
            // Length 5 forces distinct offsets between 4-byte and 8-byte alignment.
            writeNote("GNU\u0000\u0000".toByteArray(Charsets.US_ASCII), 3, ByteArray(1))
        }
        val desc = ByteBuffer.allocate(24).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(1)
            putInt(16_384)
            putLong(16_384L)
            putLong(payload.size.toLong())
        }.array()
        writeNote("ASL_EROFS\u0000".toByteArray(Charsets.US_ASCII), 0x41534c01, desc)
        val noteBytes = notes.toByteArray()

        val headerSize = 16_384
        val out = ByteArray(headerSize + payload.size)
        val buf = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)
        out[0] = 0x7f
        out[1] = 'E'.code.toByte()
        out[2] = 'L'.code.toByte()
        out[3] = 'F'.code.toByte()
        out[4] = 2 // ELFCLASS64
        out[5] = 1 // ELFDATA2LSB
        out[6] = 1 // EV_CURRENT
        buf.putShort(16, 3) // ET_DYN
        buf.putShort(18, 183) // EM_AARCH64
        buf.putInt(20, 1) // EV_CURRENT
        buf.putLong(32, 64L) // e_phoff
        buf.putShort(52, 64) // e_ehsize
        buf.putShort(54, 56) // e_phentsize
        buf.putShort(56, 1) // e_phnum

        val noteOffset = 128L
        buf.putInt(64, 4) // PT_NOTE
        buf.putInt(68, 4) // PF_R
        buf.putLong(72, noteOffset)
        buf.putLong(80, noteOffset)
        buf.putLong(88, noteOffset)
        buf.putLong(96, noteBytes.size.toLong())
        buf.putLong(104, noteBytes.size.toLong())
        buf.putLong(112, pAlign)

        System.arraycopy(noteBytes, 0, out, noteOffset.toInt(), noteBytes.size)
        System.arraycopy(payload, 0, out, headerSize, payload.size)
        return out
    }

    private fun alignPad(size: Int, align: Int): Int {
        val rem = size % align
        return if (rem == 0) 0 else align - rem
    }

    private fun writeZip(
        target: File,
        entries: List<ZipSpec>,
        insertSigningBlock: Boolean,
        comment: ByteArray,
        zip64: Boolean,
        alignStoredTo: Int = 1,
    ) {
        class WrittenEntry(
            val spec: ZipSpec,
            val nameBytes: ByteArray,
            val lfhOffset: Long,
            val compBytes: ByteArray,
            val crc: Long,
        )

        val out = ByteArrayOutputStream()
        val written = ArrayList<WrittenEntry>()
        for (spec in entries) {
            val nameBytes = spec.name.toByteArray(Charsets.UTF_8)
            val crc = CRC32().apply { update(spec.payload) }.value
            val compBytes = if (spec.method == ApkErofsLocator.ZIP_DEFLATED) {
                deflateRaw(spec.payload)
            } else {
                spec.payload
            }
            val lfhOffset = out.size().toLong()
            var extraLen = spec.lfhExtraPad
            if (spec.method == ApkErofsLocator.ZIP_STORED && alignStoredTo > 1) {
                val baseData = lfhOffset + 30L + nameBytes.size + extraLen
                val rem = (baseData % alignStoredTo).toInt()
                if (rem != 0) extraLen += alignStoredTo - rem
            }
            val lfh = ByteBuffer.allocate(30).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x04034b50)
                putShort(if (zip64) 45 else 20)
                putShort(spec.gpFlags.toShort())
                putShort(spec.method.toShort())
                putShort(0)
                putShort(0)
                putInt(if (spec.gpFlags and 0x0008 != 0) 0 else crc.toInt())
                putInt(if (spec.gpFlags and 0x0008 != 0) 0 else compBytes.size)
                putInt(if (spec.gpFlags and 0x0008 != 0) 0 else spec.payload.size)
                putShort(nameBytes.size.toShort())
                putShort(extraLen.toShort())
            }
            out.write(lfh.array())
            out.write(nameBytes)
            out.write(ByteArray(extraLen))
            out.write(compBytes)
            if (spec.gpFlags and 0x0008 != 0) {
                val dd = ByteBuffer.allocate(16).order(ByteOrder.LITTLE_ENDIAN).apply {
                    putInt(0x08074b50)
                    putInt(crc.toInt())
                    putInt(compBytes.size)
                    putInt(spec.payload.size)
                }
                out.write(dd.array())
            }
            written.add(WrittenEntry(spec, nameBytes, lfhOffset, compBytes, crc))
        }

        if (insertSigningBlock) {
            // 32-byte dummy APK Signing Block between last file entry and Central Directory.
            out.write(ByteArray(16))
            out.write("APK Sig Block 42".toByteArray(Charsets.US_ASCII))
        }

        val cdOffset = out.size().toLong()
        for (item in written) {
            val extra = if (item.spec.forceZip64Extra) {
                ByteBuffer.allocate(28).order(ByteOrder.LITTLE_ENDIAN).apply {
                    putShort(0x0001)
                    putShort(24)
                    putLong(item.spec.payload.size.toLong())
                    putLong(item.compBytes.size.toLong())
                    putLong(item.lfhOffset)
                }.array()
            } else {
                ByteArray(0)
            }
            val cd = ByteBuffer.allocate(46).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x02014b50)
                putShort(if (zip64) 45 else 20)
                putShort(if (zip64) 45 else 20)
                putShort(item.spec.gpFlags.toShort())
                putShort(item.spec.method.toShort())
                putShort(0)
                putShort(0)
                putInt(item.crc.toInt())
                putInt(if (item.spec.forceZip64Extra) -1 else item.compBytes.size)
                putInt(if (item.spec.forceZip64Extra) -1 else item.spec.payload.size)
                putShort(item.nameBytes.size.toShort())
                putShort(extra.size.toShort())
                putShort(0)
                putShort(0)
                putShort(0)
                putInt(0)
                putInt(if (item.spec.forceZip64Extra) -1 else item.lfhOffset.toInt())
            }
            out.write(cd.array())
            out.write(item.nameBytes)
            out.write(extra)
        }
        val cdSize = out.size().toLong() - cdOffset

        if (zip64) {
            val zip64EocdOffset = out.size().toLong()
            val z64 = ByteBuffer.allocate(56).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x06064b50)
                putLong(44L)
                putShort(45)
                putShort(45)
                putInt(0)
                putInt(0)
                putLong(written.size.toLong())
                putLong(written.size.toLong())
                putLong(cdSize)
                putLong(cdOffset)
            }
            out.write(z64.array())
            val loc = ByteBuffer.allocate(20).order(ByteOrder.LITTLE_ENDIAN).apply {
                putInt(0x07064b50)
                putInt(0)
                putLong(zip64EocdOffset)
                putInt(1)
            }
            out.write(loc.array())
        }

        val eocd = ByteBuffer.allocate(22).order(ByteOrder.LITTLE_ENDIAN).apply {
            putInt(0x06054b50)
            putShort(0)
            putShort(0)
            putShort(if (zip64) -1 else written.size.toShort())
            putShort(if (zip64) -1 else written.size.toShort())
            putInt(if (zip64) -1 else cdSize.toInt())
            putInt(if (zip64) -1 else cdOffset.toInt())
            putShort(comment.size.toShort())
        }
        out.write(eocd.array())
        out.write(comment)
        target.writeBytes(out.toByteArray())
    }

    private fun deflateRaw(bytes: ByteArray): ByteArray {
        val deflater = Deflater(Deflater.DEFAULT_COMPRESSION, true)
        deflater.setInput(bytes)
        deflater.finish()
        val out = ByteArrayOutputStream()
        val buf = ByteArray(4096)
        while (!deflater.finished()) {
            val n = deflater.deflate(buf)
            if (n > 0) out.write(buf, 0, n)
        }
        deflater.end()
        return out.toByteArray()
    }
}
