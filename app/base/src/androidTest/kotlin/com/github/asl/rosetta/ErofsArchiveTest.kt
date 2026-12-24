package com.github.asl.rosetta

import android.content.Context
import android.content.ContextWrapper
import android.os.ParcelFileDescriptor
import android.system.Os
import android.system.OsConstants
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.foundation.io.ErofsArchive
import java.io.File
import java.security.MessageDigest
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Verifies [ErofsArchive] on-device reading, offset-0 mappable AppFuse FDs, and cache fallback. */
class ErofsArchiveTest {
    @Test
    fun fontsErofsExposesStreamAndMappableProxyFdWithFallback() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        ErofsArchive.openAsset("fonts.erofs", app).use { archive ->
            assertTrue(archive.exists(MONO_PATH))
            val expectedBytes = archive.openEntryStream(MONO_PATH).use { it.readBytes() }
            assertTrue(expectedBytes.size > 100_000)

            archive.dupEntryFd(MONO_PATH, app).use { pfd ->
                verifyPrivateMappable(pfd)
                assertEquals(expectedBytes.size.toLong(), Os.fstat(pfd.fileDescriptor).st_size)
                assertArrayEquals(expectedBytes, readAllAtOffset0(pfd, expectedBytes.size))
            }
        }

        // Verify AppFuse-unavailable fallback writes, reuses, and prunes stale cache entries.
        val cacheDir = TestFixtures.tempDir(app.cacheDir, "erofs-entry-fallback")
        val fallbackCtx = FallbackContext(app, cacheDir)
        val archiveScope = MessageDigest.getInstance("SHA-256")
            .digest("asset:fonts.erofs".toByteArray(Charsets.UTF_8))
            .toHexString(0, 16)
        val stagingRoot = File(File(cacheDir, "erofs-entry-fd"), archiveScope)
        val siblingArchiveFile = File(File(cacheDir, "erofs-entry-fd"), "sibling-archive/keep")
            .apply {
                check(requireNotNull(parentFile).mkdirs())
                writeText("keep")
            }
        val staleDir = File(stagingRoot, "stale-old-apk").apply {
            check(mkdirs())
            File(this, "old.asset").writeText("obsolete")
        }
        try {
            val (firstIno, expected) = ErofsArchive.openAsset("fonts.erofs", fallbackCtx)
                .use { erofs ->
                    val bytes = erofs.openEntryStream(CONF_PATH).use { it.readBytes() }
                    val stat = erofs.dupEntryFd(CONF_PATH, fallbackCtx).use { pfd ->
                        verifyPrivateMappable(pfd)
                        assertArrayEquals(bytes, readAllAtOffset0(pfd, bytes.size))
                        Os.fstat(pfd.fileDescriptor)
                    }
                    stat.st_ino to bytes
                }
            assertFalse("Stale cache directory must be pruned", staleDir.exists())
            assertTrue("Sibling archive cache must remain intact", siblingArchiveFile.exists())
            assertTrue(expected.decodeToString().contains("HarmonyOS Sans"))

            ErofsArchive.openAsset("fonts.erofs", fallbackCtx).use { erofs ->
                erofs.dupEntryFd(CONF_PATH, fallbackCtx).use { pfd ->
                    assertEquals(firstIno, Os.fstat(pfd.fileDescriptor).st_ino)
                }
            }
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    private fun verifyPrivateMappable(file: ParcelFileDescriptor) {
        val page = Os.sysconf(OsConstants._SC_PAGESIZE)
        val addr = Os.mmap(
            0,
            page,
            OsConstants.PROT_READ,
            OsConstants.MAP_PRIVATE,
            file.fileDescriptor,
            0,
        )
        Os.munmap(addr, page)
    }

    private fun readAllAtOffset0(file: ParcelFileDescriptor, length: Int): ByteArray {
        val out = ByteArray(length)
        var done = 0
        while (done < length) {
            val n = Os.pread(file.fileDescriptor, out, done, length - done, done.toLong())
            assertTrue("Unexpected EOF at $done/$length", n > 0)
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
        const val MONO_PATH = "jetbrains-mono/JetBrainsMono-Variable.ttf"
        const val CONF_PATH = "conf.d/60-asl-host-fonts.conf"
    }
}
