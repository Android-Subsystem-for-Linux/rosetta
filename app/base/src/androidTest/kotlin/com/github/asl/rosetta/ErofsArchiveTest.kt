package com.github.asl.rosetta

import android.graphics.Typeface
import android.system.Os
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.font.createFontFamilyResolver
import androidx.test.platform.app.InstrumentationRegistry
import com.github.asl.foundation.io.AssetSlices
import com.github.asl.foundation.io.ErofsArchive
import com.github.asl.rosetta.ui.theme.AppFonts
import java.io.File
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Verifies [ErofsArchive] zero-copy direct buffers, [AppFonts] loading, and synthetic fallback. */
class ErofsArchiveTest {
    @Test
    fun fontsErofsMapsDirectBuffersAndLoadsAppFonts() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        ErofsArchive.openAsset(FONTS_IMAGE, app).use { archive ->
            assertTrue(archive.exists(MONO_PATH))
            val expectedMono = archive.openEntryStream(MONO_PATH).use { it.readBytes() }
            assertTrue(expectedMono.size > 100_000)
            val monoBuffer = archive.mapEntryByteBuffer(MONO_PATH)
            assertTrue("FLAT_PLAIN .ttf buffer must be direct", monoBuffer.isDirect)
            assertTrue("Mapped .ttf buffer must be read-only", monoBuffer.isReadOnly)
            assertArrayEquals(expectedMono, readBufferBytes(monoBuffer))

            assertTrue(archive.exists(CONF_PATH))
            val expectedConf = archive.openEntryStream(CONF_PATH).use { it.readBytes() }
            val confBuffer = archive.mapEntryByteBuffer(CONF_PATH)
            assertTrue("FLAT_INLINE .conf buffer must be direct", confBuffer.isDirect)
            assertTrue("Mapped .conf buffer must be read-only", confBuffer.isReadOnly)
            val confBytes = readBufferBytes(confBuffer)
            assertArrayEquals(expectedConf, confBytes)
            assertTrue(confBytes.decodeToString().contains("HarmonyOS Sans"))
        }

        val resolver = createFontFamilyResolver(app)
        val sansNormal = resolver.resolve(AppFonts.sans, FontWeight.Normal).value as? Typeface
        val sansBold = resolver.resolve(AppFonts.sans, FontWeight.Bold).value as? Typeface
        assertNotNull("AppFonts.sans Normal must load", sansNormal)
        assertNotNull("AppFonts.sans Bold must load", sansBold)
        assertEquals(FontWeight.Normal.weight, requireNotNull(sansNormal).weight)
        assertEquals(FontWeight.Bold.weight, requireNotNull(sansBold).weight)

        for (weight in listOf(
            FontWeight.Normal,
            FontWeight.Medium,
            FontWeight.SemiBold,
            FontWeight.Bold,
        )) {
            val mono = resolver.resolve(AppFonts.mono, weight).value as? Typeface
            assertNotNull("AppFonts.mono $weight must load", mono)
            assertEquals(weight.weight, requireNotNull(mono).weight)
        }
    }

    @Test
    fun syntheticCompressedApkFallbackWorksForErofsArchive() {
        val app = InstrumentationRegistry.getInstrumentation().targetContext
        val cacheDir = TestFixtures.tempDir(app.cacheDir, "erofs-archive-fallback")
        val syntheticApk = File(cacheDir, "synthetic-fonts-deflated.apk")
        AssetSlices.openErofsSlice(app, FONTS_IMAGE).use { direct ->
            AssetSlicesAndroidTest.buildSyntheticDeflatedApk(
                syntheticApk,
                FONTS_APK_ENTRY,
                direct,
            )
        }
        val fallbackCtx = AssetSlicesAndroidTest.SyntheticApkContext(app, cacheDir, syntheticApk)
        val archiveScope = AssetSlicesAndroidTest.scopeHash(FONTS_IMAGE)
        val stagingRoot = File(File(cacheDir, AssetSlicesAndroidTest.STAGING_SUBDIR), archiveScope)
        val siblingArchiveFile = File(
            File(cacheDir, AssetSlicesAndroidTest.STAGING_SUBDIR),
            "sibling-archive/keep",
        ).apply {
            check(requireNotNull(parentFile).mkdirs())
            writeText("keep")
        }
        val staleDir = File(stagingRoot, "stale-old-apk").apply {
            check(mkdirs())
            File(this, "old.asset").writeText("obsolete")
        }
        try {
            val expectedConf = ErofsArchive.openAsset(FONTS_IMAGE, fallbackCtx).use { erofs ->
                val streamed = erofs.openEntryStream(CONF_PATH).use { it.readBytes() }
                val mapped = readBufferBytes(erofs.mapEntryByteBuffer(CONF_PATH))
                assertArrayEquals(streamed, mapped)
                streamed
            }
            assertFalse("Stale cache directory must be pruned", staleDir.exists())
            assertTrue("Sibling archive cache must remain intact", siblingArchiveFile.exists())
            assertTrue(expectedConf.decodeToString().contains("HarmonyOS Sans"))

            val cachedFile = stagingRoot.walk().single { it.isFile && it.name.endsWith(".asset") }
            val firstIno = Os.stat(cachedFile.path).st_ino
            ErofsArchive.openAsset(FONTS_IMAGE, fallbackCtx).use { erofs ->
                assertTrue(erofs.exists(MONO_PATH))
            }
            assertEquals(firstIno, Os.stat(cachedFile.path).st_ino)
        } finally {
            cacheDir.deleteRecursively()
        }
    }

    private fun readBufferBytes(buffer: java.nio.ByteBuffer): ByteArray {
        val copy = buffer.duplicate()
        val out = ByteArray(copy.remaining())
        copy.get(out)
        return out
    }

    private companion object {
        const val FONTS_IMAGE = "fonts.erofs"
        const val FONTS_APK_ENTRY = "lib/arm64-v8a/libasl.erofs.fonts.so"
        const val MONO_PATH = "jetbrains-mono/JetBrainsMono-Variable.ttf"
        const val CONF_PATH = "conf.d/60-asl-host-fonts.conf"
    }
}
