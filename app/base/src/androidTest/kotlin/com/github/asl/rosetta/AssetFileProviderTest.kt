package com.github.asl.rosetta

import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ProviderInfo
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.sys.core.AssetFileProvider
import java.io.File
import java.io.FileNotFoundException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.security.MessageDigest
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withContext
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** Verifies [AssetFileProvider] raw EROFS slice delivery, shared inode caching, and fallback. */
class AssetFileProviderTest {
    @Test
    fun crossProcessOpenSharesMappableErofsInode() {
        AssetFileProvider.open(IMAGE_NAME).use { first ->
            AssetFileProvider.open(IMAGE_NAME).use { second ->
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

    @Test
    fun fallbackCacheReusesValidCopyPrunesStaleAndRebuildsCorrupted() =
        runBlocking(Dispatchers.IO) {
            val app = InstrumentationRegistry.getInstrumentation().targetContext
            val (expectedSize, expectedBoundary) = AssetFileProvider.open(IMAGE_NAME).use {
                Os.fstat(it.fileDescriptor).st_size to
                    readSpan(it, MULTI_BLOCK_OFFSET, MULTI_BLOCK_LEN)
            }
            val cacheDir = TestFixtures.tempDir(app.cacheDir, "asset-fallback")
            val fallbackContext = FallbackContext(app, cacheDir)
            val uri = AssetFileProvider.uri(IMAGE_NAME)
            val imageScope = MessageDigest.getInstance("SHA-256")
                .digest(IMAGE_NAME.toByteArray(Charsets.UTF_8))
                .toHexString(0, 16)
            val stagingRoot = File(File(cacheDir, "asset-fd"), imageScope)
            val siblingAssetFile = File(File(cacheDir, "asset-fd"), "sibling-asset/keep").apply {
                check(requireNotNull(parentFile).mkdirs())
                writeText("keep")
            }
            val staleDir = File(stagingRoot, "stale-old-apk").apply {
                check(mkdirs())
                File(this, "old.asset").writeText("obsolete")
            }
            try {
                val firstStat = withProvider(fallbackContext) { provider ->
                    provider.openFile(uri, "r").use { file ->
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

                // A restarted provider for the same APK reuses the cached file without recopying.
                val secondStat = withProvider(fallbackContext) { provider ->
                    provider.openFile(uri, "r").use { file ->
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
                val rebuiltStat = withProvider(fallbackContext) { provider ->
                    provider.openFile(uri, "r").use { file ->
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
    fun invalidPathsModesAndMissingAssetsAreRejected() = runBlocking(Dispatchers.IO) {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val authority = AssetFileProvider.authority
        withProvider(app) { provider ->
            val missing = AssetFileProvider.uri("does-not-exist.erofs")
            assertTrue(
                runCatching { provider.openFile(missing, "r") }
                    .exceptionOrNull() is FileNotFoundException,
            )
            assertTrue(
                runCatching { provider.openFile(AssetFileProvider.uri(IMAGE_NAME), "rw") }
                    .exceptionOrNull() is IllegalArgumentException,
            )
            for (path in listOf("/", "/../core.erofs", "/a//b", "/./core.erofs")) {
                val uri = Uri.Builder().scheme("content").authority(authority).path(path).build()
                assertTrue(
                    "Path $path should fail",
                    runCatching { provider.openFile(uri, "r") }
                        .exceptionOrNull() is IllegalArgumentException,
                )
            }
        }
    }

    // Detekt's SuspendFunInFinallySection only recognizes bare NonCancellable, not NonCancellable + Dispatcher.
    @Suppress("SuspendFunInFinallySection")
    private suspend fun <T> withProvider(
        context: Context,
        block: suspend (AssetFileProvider) -> T,
    ): T {
        val provider = withContext(Dispatchers.Main) {
            AssetFileProvider().also { it.attachInfo(context, ProviderInfo()) }
        }
        return try {
            block(provider)
        } finally {
            withContext(NonCancellable + Dispatchers.Main) { provider.shutdown() }
        }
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
        const val EROFS_SUPERBLOCK_OFFSET = 1024L
        const val EROFS_MAGIC_V1 = 0xe0f5e1e2.toInt()
        const val EROFS_BLKSZBITS_16K = 14
        const val MULTI_BLOCK_OFFSET = 131_072L - 64L
        const val MULTI_BLOCK_LEN = 128
    }
}
