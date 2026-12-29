package com.github.asl.sys.inference.qnn

import android.content.res.AssetFileDescriptor
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class QnnBackendProviderTest {
    @Test
    fun buildAdspLibraryPathPrependsSkelDirWithoutDuplicates() {
        val dir = QnnBackendProvider.SKEL_VIRTUAL_DIR
        val built = QnnBackendProvider.buildAdspLibraryPath(
            skelDir = dir,
            existing = "/vendor/lib/rfsa/adsp;/custom/dsp",
        )
        assertEquals(
            "$dir;/vendor/lib/rfsa/adsp;/custom/dsp;/vendor/dsp/cdsp;/system/lib/rfsa/adsp",
            built,
        )
        // Re-running with the already-built path must be idempotent.
        assertEquals(built, QnnBackendProvider.buildAdspLibraryPath(dir, built))
    }

    @Test
    fun skelManifestDeclaresAllSevenHexagonSkelsWithPositiveSizes() {
        val expectedArchs = listOf(68, 69, 73, 75, 79, 81, 85)
        val expectedNames = expectedArchs.map { arch -> "libQnnHtpV${arch}Skel.so" }.toSet()
        assertEquals(expectedNames, QnnSkelManifest.SIZES.keys)
        for ((name, size) in QnnSkelManifest.SIZES) {
            assertTrue("Expected positive uncompressed size for $name, got $size", size > 0L)
        }
    }

    @Test
    fun validateAssetSliceLengthRejectsUnknownLengthAtNonZeroOffsetAndNonPositiveSizes() {
        assertNull(
            QnnBackendProvider.validateAssetSliceLength(
                startOffset = 4096L,
                declaredLength = AssetFileDescriptor.UNKNOWN_LENGTH,
                totalLength = 100_000L,
            ),
        )
        assertNull(
            QnnBackendProvider.validateAssetSliceLength(
                startOffset = -1L,
                declaredLength = 1024L,
                totalLength = 1024L,
            ),
        )
        assertNull(
            QnnBackendProvider.validateAssetSliceLength(
                startOffset = 0L,
                declaredLength = 0L,
                totalLength = 0L,
            ),
        )
        assertEquals(
            16_910_000L,
            QnnBackendProvider.validateAssetSliceLength(
                startOffset = 16_384L,
                declaredLength = 16_910_000L,
                totalLength = 16_910_000L,
            ),
        )
        assertEquals(
            12_345L,
            QnnBackendProvider.validateAssetSliceLength(
                startOffset = 0L,
                declaredLength = AssetFileDescriptor.UNKNOWN_LENGTH,
                totalLength = 12_345L,
            ),
        )
    }
}
