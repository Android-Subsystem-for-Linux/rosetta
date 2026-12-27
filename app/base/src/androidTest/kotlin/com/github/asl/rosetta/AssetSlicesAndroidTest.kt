package com.github.asl.rosetta

import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ApplicationInfo
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.foundation.io.AssetSlice
import com.github.asl.foundation.io.AssetSlices
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import java.util.zip.ZipEntry
import java.util.zip.ZipOutputStream
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * Verifies [AssetSlices] direct APK/split/nativeLibDir slice delivery, independent `dup()` FDs,
 * and compressed-APK staging fallback.
 */
class AssetSlicesAndroidTest {
    @Test
    fun poolDeliversDirectAlignedSliceWithIndependentDupFds() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val pageSize = Os.sysconf(OsConstants._SC_PAGESIZE)
        val imageScope = scopeHash(IMAGE_NAME)
        val stagingRoot = File(File(app.cacheDir, STAGING_SUBDIR), imageScope)
        val expectedInodes = installedContainerInodes(app.applicationInfo, SO_NAME)
        assertTrue(
            "No installed APK/split or nativeLibraryDir candidate found",
            expectedInodes.isNotEmpty(),
        )

        val located = AssetSlices.locateErofsSlice(
            context = app,
            imageName = IMAGE_NAME,
            cacheSubdir = STAGING_SUBDIR,
        )
        assertTrue("Direct slice offset must be positive: ${located.offset}", located.offset > 0L)
        assertEquals(0L, located.offset % pageSize)
        assertTrue("Direct slice length must be positive: ${located.length}", located.length > 0L)

        AssetSlices.Pool().use { pool ->
            val first = openFromPool(app, pool, IMAGE_NAME)
            val second = openFromPool(app, pool, IMAGE_NAME)
            try {
                val firstStat = Os.fstat(first.fd.fileDescriptor)
                val secondStat = Os.fstat(second.fd.fileDescriptor)
                assertNotEquals(
                    "Each pool.dup call must return an independent FD number",
                    first.fd.fd,
                    second.fd.fd,
                )
                assertEquals(firstStat.st_dev, secondStat.st_dev)
                assertEquals(firstStat.st_ino, secondStat.st_ino)
                assertEquals(first.offset, second.offset)
                assertEquals(first.length, second.length)
                assertEquals(located.offset, first.offset)
                assertEquals(located.length, first.length)
                assertEquals(0L, first.offset % pageSize)
                assertTrue(
                    "Direct slice inode must match installed APK/split or nativeLibraryDir",
                    (firstStat.st_dev to firstStat.st_ino) in expectedInodes,
                )
                assertFalse(
                    "Direct slice fast path must not stage into cache/asset-fd",
                    stagingRoot.exists(),
                )
                verifyMappableErofs(first)
                val expectedSpan = readSpan(first, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN)
                first.close()
                verifyMappableErofs(second)
                assertArrayEquals(
                    expectedSpan,
                    readSpan(second, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN),
                )
            } finally {
                first.close()
                second.close()
            }
        }
    }

    @Test
    fun compressedSyntheticApkFallsBackReusesPrunesAndRebuilds() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val cacheDir = TestFixtures.tempDir(app.cacheDir, "asset-fallback")
        val syntheticApk = File(cacheDir, "synthetic-deflated.apk")
        val (expectedSize, expectedBoundary) = AssetSlices.openErofsSlice(
            context = app,
            imageName = IMAGE_NAME,
            cacheSubdir = STAGING_SUBDIR,
            requireSharedMapping = true,
        ).use { direct ->
            buildSyntheticDeflatedApk(syntheticApk, APK_ENTRY_NAME, direct)
            direct.length to readSpan(direct, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN)
        }
        val fallbackContext = SyntheticApkContext(app, cacheDir, syntheticApk)
        val imageScope = scopeHash(IMAGE_NAME)
        val stagingRoot = File(File(cacheDir, STAGING_SUBDIR), imageScope)
        val siblingAssetFile = File(File(cacheDir, STAGING_SUBDIR), "sibling-asset/keep").apply {
            check(requireNotNull(parentFile).mkdirs())
            writeText("keep")
        }
        val staleDir = File(stagingRoot, "stale-old-apk").apply {
            check(mkdirs())
            File(this, "old.asset").writeText("obsolete")
        }
        try {
            val firstStat = AssetSlices.Pool().use { pool ->
                openFromPool(fallbackContext, pool, IMAGE_NAME).use { slice ->
                    assertEquals(0L, slice.offset)
                    assertEquals(expectedSize, slice.length)
                    verifyMappableErofs(slice)
                    assertArrayEquals(
                        expectedBoundary,
                        readSpan(slice, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN),
                    )
                    Os.fstat(slice.fd.fileDescriptor)
                }
            }
            assertEquals(expectedSize, firstStat.st_size)
            assertFalse("Stale cache directory must be pruned", staleDir.exists())
            assertTrue("Sibling asset cache must remain intact", siblingAssetFile.exists())
            val cachedFile = stagingRoot.walk().single { it.isFile && it.name.endsWith(".asset") }

            val located = AssetSlices.locateErofsSlice(
                context = fallbackContext,
                imageName = IMAGE_NAME,
                cacheSubdir = STAGING_SUBDIR,
            )
            assertEquals(cachedFile.path, located.path)
            assertEquals(0L, located.offset)
            assertEquals(expectedSize, located.length)

            val secondStat = AssetSlices.Pool().use { pool ->
                openFromPool(fallbackContext, pool, IMAGE_NAME).use { slice ->
                    verifyMappableErofs(slice)
                    Os.fstat(slice.fd.fileDescriptor)
                }
            }
            assertEquals(firstStat.st_dev, secondStat.st_dev)
            assertEquals(firstStat.st_ino, secondStat.st_ino)
            assertEquals(firstStat.st_mtim.tv_sec, secondStat.st_mtim.tv_sec)
            assertEquals(firstStat.st_mtim.tv_nsec, secondStat.st_mtim.tv_nsec)

            cachedFile.writeText("corrupted")
            val rebuiltStat = AssetSlices.Pool().use { pool ->
                openFromPool(fallbackContext, pool, IMAGE_NAME).use { slice ->
                    verifyMappableErofs(slice)
                    Os.fstat(slice.fd.fileDescriptor)
                }
            }
            assertNotEquals(firstStat.st_ino, rebuiltStat.st_ino)
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    @Test
    fun invalidPathsAndMissingAssetsAreRejected() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        AssetSlices.Pool().use { pool ->
            assertTrue(
                runCatching { openFromPool(app, pool, "does-not-exist.erofs") }
                    .exceptionOrNull() is FileNotFoundException,
            )
            for (path in listOf(
                "",
                "../core.erofs",
                "a//b.erofs",
                "./core.erofs",
                "a.b/core.erofs",
                "core.bin",
            )) {
                assertTrue(
                    "Path $path should fail",
                    runCatching { openFromPool(app, pool, path) }
                        .exceptionOrNull() is IllegalArgumentException,
                )
            }
        }
    }

    private fun openFromPool(context: Context, pool: AssetSlices.Pool, name: String): AssetSlice =
        pool.dup(name) {
            AssetSlices.openErofsSlice(
                context = context,
                imageName = name,
                cacheSubdir = STAGING_SUBDIR,
                requireSharedMapping = true,
            )
        }

    private fun installedContainerInodes(
        info: ApplicationInfo,
        soName: String,
    ): Set<Pair<Long, Long>> {
        val candidates = ArrayList<File>()
        info.nativeLibraryDir?.takeIf { it.isNotEmpty() }?.let { libDir ->
            candidates.add(File(libDir, soName))
        }
        info.sourceDir?.takeIf { it.isNotEmpty() }?.let { candidates.add(File(it)) }
        info.splitSourceDirs?.filter { it.isNotEmpty() }?.forEach { candidates.add(File(it)) }
        val inodes = HashSet<Pair<Long, Long>>()
        for (file in candidates) {
            if (!file.isFile) continue
            val stat = Os.stat(file.path)
            inodes.add(stat.st_dev to stat.st_ino)
        }
        return inodes
    }

    private fun verifyMappableErofs(slice: AssetSlice) {
        val page = Os.sysconf(OsConstants._SC_PAGESIZE)
        val address = Os.mmap(
            0,
            page,
            OsConstants.PROT_READ,
            OsConstants.MAP_SHARED,
            slice.fd.fileDescriptor,
            slice.offset,
        )
        Os.munmap(address, page)

        val header = ByteArray(16)
        assertEquals(
            header.size,
            Os.pread(
                slice.fd.fileDescriptor,
                header,
                0,
                header.size,
                slice.offset + EROFS_SUPERBLOCK_OFFSET,
            ),
        )
        val magic = ByteBuffer.wrap(header, 0, 4).order(ByteOrder.LITTLE_ENDIAN).int
        assertEquals(EROFS_MAGIC_V1, magic)
        assertEquals(EROFS_BLKSZBITS_16K, header[12].toInt() and 0xFF)
    }

    private fun readSpan(slice: AssetSlice, relOffset: Long, length: Int): ByteArray {
        val out = ByteArray(length)
        var done = 0
        while (done < length) {
            val n = Os.pread(
                slice.fd.fileDescriptor,
                out,
                done,
                length - done,
                slice.offset + relOffset + done,
            )
            assertTrue("Unexpected EOF reading offset=${relOffset + done}", n > 0)
            done += n
        }
        return out
    }

    internal class SyntheticApkContext(
        base: Context,
        private val isolatedCacheDir: File,
        syntheticApk: File,
    ) : ContextWrapper(base) {
        private val fakeInfo = ApplicationInfo(base.applicationInfo).apply {
            sourceDir = syntheticApk.path
            publicSourceDir = syntheticApk.path
            splitSourceDirs = null
            splitPublicSourceDirs = null
            nativeLibraryDir = null
        }

        override fun getApplicationContext(): Context = this

        override fun getCacheDir(): File = isolatedCacheDir

        override fun getApplicationInfo(): ApplicationInfo = fakeInfo
    }

    internal companion object {
        private const val IMAGE_NAME = "core.erofs"
        private const val SO_NAME = "libasl.erofs.core.so"
        private const val APK_ENTRY_NAME = "lib/arm64-v8a/$SO_NAME"
        const val STAGING_SUBDIR = "asset-fd"
        private const val ELF_HEADER_SIZE = 0x4000
        private const val ELF_TYPE_DYN: Short = 3
        private const val ELF_MACHINE_AARCH64: Short = 183
        private const val PT_NOTE = 4
        private const val PF_R = 4
        private const val NOTE_TYPE_ASL_EROFS = 0x41534c01
        private const val EROFS_SUPERBLOCK_OFFSET = 1024L
        private const val EROFS_MAGIC_V1 = 0xe0f5e1e2.toInt()
        private const val EROFS_BLKSZBITS_16K = 14
        private const val MULTI_BLOCK_OFFSET = 131_072L - 64L
        private const val MULTI_BLOCK_LEN = 128

        fun scopeHash(imageName: String): String = MessageDigest.getInstance("SHA-256")
            .digest(imageName.toByteArray(Charsets.UTF_8))
            .toHexString(0, 16)

        fun buildSyntheticDeflatedApk(apkFile: File, entryName: String, slice: AssetSlice) {
            val header = buildMinimalErofsElfHeader(slice.length)
            ZipOutputStream(FileOutputStream(apkFile)).use { zip ->
                val entry = ZipEntry(entryName).apply { method = ZipEntry.DEFLATED }
                zip.putNextEntry(entry)
                zip.write(header)
                val chunk = ByteArray(64 * 1024)
                var copied = 0L
                while (copied < slice.length) {
                    val toRead = minOf(chunk.size.toLong(), slice.length - copied).toInt()
                    val n = Os.pread(
                        slice.fd.fileDescriptor,
                        chunk,
                        0,
                        toRead,
                        slice.offset + copied,
                    )
                    check(n > 0) { "Unexpected EOF copying slice at $copied/${slice.length}" }
                    zip.write(chunk, 0, n)
                    copied += n.toLong()
                }
                zip.closeEntry()
            }
        }

        private fun buildMinimalErofsElfHeader(payloadSize: Long): ByteArray {
            val header = ByteArray(ELF_HEADER_SIZE)
            val buf = ByteBuffer.wrap(header).order(ByteOrder.LITTLE_ENDIAN)
            header[0] = 0x7f
            header[1] = 'E'.code.toByte()
            header[2] = 'L'.code.toByte()
            header[3] = 'F'.code.toByte()
            header[4] = 2 // ELFCLASS64
            header[5] = 1 // ELFDATA2LSB
            header[6] = 1 // EV_CURRENT
            buf.putShort(16, ELF_TYPE_DYN)
            buf.putShort(18, ELF_MACHINE_AARCH64)
            buf.putInt(20, 1)
            buf.putLong(32, 64L) // e_phoff
            buf.putShort(52, 64) // e_ehsize
            buf.putShort(54, 56) // e_phentsize
            buf.putShort(56, 1) // e_phnum

            // PT_NOTE program header at offset 64 pointing to the 48-byte ASL_EROFS note at 128.
            buf.putInt(64, PT_NOTE)
            buf.putInt(68, PF_R)
            buf.putLong(72, 128L)
            buf.putLong(80, 128L)
            buf.putLong(88, 128L)
            buf.putLong(96, 48L)
            buf.putLong(104, 48L)
            buf.putLong(112, 4L)

            buf.putInt(128, 10) // n_namesz ("ASL_EROFS\0")
            buf.putInt(132, 24) // n_descsz
            buf.putInt(136, NOTE_TYPE_ASL_EROFS)
            val name = "ASL_EROFS\u0000".toByteArray(Charsets.US_ASCII)
            System.arraycopy(name, 0, header, 140, name.size)
            buf.putInt(152, 1) // version
            buf.putInt(156, 16_384) // block_size
            buf.putLong(160, ELF_HEADER_SIZE.toLong()) // payload_offset
            buf.putLong(168, payloadSize) // payload_size
            return header
        }
    }
}
