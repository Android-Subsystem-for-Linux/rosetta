package com.github.asl.rosetta

import android.content.Context
import android.content.ContextWrapper
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.foundation.io.ProxyAssetFds
import java.io.File
import java.io.FileNotFoundException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Verifies [ProxyAssetFds] process-local EROFS slice delivery, shared inode caching, and fallback. */
class ProxyAssetFdsAndroidTest {
    @Test
    fun poolSharesMappableErofsInode() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        ProxyAssetFds.Pool().use { pool ->
            openFromPool(app, pool, IMAGE_NAME).use { first ->
                openFromPool(app, pool, IMAGE_NAME).use { second ->
                    val firstStat = Os.fstat(first.fileDescriptor)
                    val secondStat = Os.fstat(second.fileDescriptor)
                    assertEquals(firstStat.st_dev, secondStat.st_dev)
                    assertEquals(firstStat.st_ino, secondStat.st_ino)
                    assertEquals(firstStat.st_size, secondStat.st_size)
                    verifyMappableErofs(first)
                    assertArrayEquals(
                        readSpan(first, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN),
                        readSpan(second, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN),
                    )
                }
            }
        }
    }

    @Test
    fun fallbackCacheReusesValidCopyPrunesStaleAndRebuildsCorrupted() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val (expectedSize, expectedBoundary) = ProxyAssetFds.openAssetSliceFd(
            context = app,
            assetName = IMAGE_NAME,
            cacheSubdir = STAGING_SUBDIR,
            requireSharedMapping = true,
        ).use {
            Os.fstat(it.fileDescriptor).st_size to
                readSpan(it, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN)
        }
        val cacheDir = TestFixtures.tempDir(app.cacheDir, "asset-fallback")
        val fallbackContext = FallbackContext(app, cacheDir)
        val imageScope = MessageDigest.getInstance("SHA-256")
            .digest(IMAGE_NAME.toByteArray(Charsets.UTF_8))
            .toHexString(0, 16)
        val stagingRoot = File(File(cacheDir, STAGING_SUBDIR), imageScope)
        val siblingAssetFile = File(
            File(cacheDir, STAGING_SUBDIR),
            "sibling-asset/keep",
        ).apply {
            check(requireNotNull(parentFile).mkdirs())
            writeText("keep")
        }
        val staleDir = File(stagingRoot, "stale-old-apk").apply {
            check(mkdirs())
            File(this, "old.asset").writeText("obsolete")
        }
        try {
            val firstStat = ProxyAssetFds.Pool().use { pool ->
                openFromPool(fallbackContext, pool, IMAGE_NAME).use { file ->
                    verifyMappableErofs(file)
                    assertArrayEquals(
                        expectedBoundary,
                        readSpan(file, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN),
                    )
                    Os.fstat(file.fileDescriptor)
                }
            }
            assertEquals(expectedSize, firstStat.st_size)
            assertFalse("Stale cache directory must be pruned", staleDir.exists())
            assertTrue("Sibling asset cache must remain intact", siblingAssetFile.exists())
            val cachedFile =
                stagingRoot.walk().single { it.isFile && it.name.endsWith(".asset") }

            // A new pool for the same APK reuses the cached file without recopying.
            val secondStat = ProxyAssetFds.Pool().use { pool ->
                openFromPool(fallbackContext, pool, IMAGE_NAME).use { file ->
                    verifyMappableErofs(file)
                    Os.fstat(file.fileDescriptor)
                }
            }
            assertEquals(firstStat.st_dev, secondStat.st_dev)
            assertEquals(firstStat.st_ino, secondStat.st_ino)
            assertEquals(firstStat.st_mtim.tv_sec, secondStat.st_mtim.tv_sec)
            assertEquals(firstStat.st_mtim.tv_nsec, secondStat.st_mtim.tv_nsec)

            // Truncating the cached file forces atomic replacement on next open.
            cachedFile.writeText("corrupted")
            val rebuiltStat = ProxyAssetFds.Pool().use { pool ->
                openFromPool(fallbackContext, pool, IMAGE_NAME).use { file ->
                    verifyMappableErofs(file)
                    Os.fstat(file.fileDescriptor)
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
        ProxyAssetFds.Pool().use { pool ->
            assertTrue(
                runCatching { openFromPool(app, pool, "does-not-exist.erofs") }
                    .exceptionOrNull() is FileNotFoundException,
            )
            for (path in listOf("", "../core.erofs", "a//b", "./core.erofs")) {
                assertTrue(
                    "Path $path should fail",
                    runCatching { openFromPool(app, pool, path) }
                        .exceptionOrNull() is IllegalArgumentException,
                )
            }
        }
    }

    private fun openFromPool(
        context: Context,
        pool: ProxyAssetFds.Pool,
        name: String,
    ): ParcelFileDescriptor = pool.dup(name) {
        ProxyAssetFds.openAssetSliceFd(
            context = context,
            assetName = name,
            cacheSubdir = STAGING_SUBDIR,
            requireSharedMapping = true,
        )
    }

    private fun verifyMappableErofs(file: ParcelFileDescriptor) {
        val page = Os.sysconf(OsConstants._SC_PAGESIZE)
        val address = Os.mmap(
            0,
            page,
            OsConstants.PROT_READ,
            OsConstants.MAP_SHARED,
            file.fileDescriptor,
            0,
        )
        Os.munmap(address, page)

        val header = ByteArray(16)
        assertEquals(
            header.size,
            Os.pread(file.fileDescriptor, header, 0, header.size, EROFS_SUPERBLOCK_OFFSET),
        )
        val magic = ByteBuffer.wrap(header, 0, 4).order(ByteOrder.LITTLE_ENDIAN).int
        assertEquals(EROFS_MAGIC_V1, magic)
        assertEquals(EROFS_BLKSZBITS_16K, header[12].toInt() and 0xFF)
    }

    private fun readSpan(file: ParcelFileDescriptor, offset: Long, length: Int): ByteArray {
        val out = ByteArray(length)
        var done = 0
        while (done < length) {
            val n = Os.pread(file.fileDescriptor, out, done, length - done, offset + done)
            assertTrue("Unexpected EOF reading offset=${offset + done}", n > 0)
            done += n
        }
        return out
    }

    private class FallbackContext(base: Context, private val isolatedCacheDir: File) :
        ContextWrapper(base) {
        override fun getApplicationContext(): Context = this

        override fun getCacheDir(): File = isolatedCacheDir

        override fun getSystemService(name: String): Any? =
            if (name == Context.STORAGE_SERVICE) null else super.getSystemService(name)
    }

    private companion object {
        const val IMAGE_NAME = "core.erofs"
        const val STAGING_SUBDIR = "asset-fd"
        const val EROFS_SUPERBLOCK_OFFSET = 1024L
        const val EROFS_MAGIC_V1 = 0xe0f5e1e2.toInt()
        const val EROFS_BLKSZBITS_16K = 14
        const val MULTI_BLOCK_OFFSET = 131_072L - 64L
        const val MULTI_BLOCK_LEN = 128
    }
}
