package com.github.asl.sys.inference.qnn

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class QnnBackendProviderTest {
    @Test
    fun buildAdspLibraryPathPrependsSkelDirWithoutDuplicates() {
        val dir = "/data/user/0/com.github.asl.rosetta/no_backup/zstd-bundles/qnn/2.53.0-ort2.9.0"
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
    fun bundleManifestCoversAllEighteenQnnLibrariesAndCombinedVersion() {
        assertEquals("2.53.0-ort2.9.0", QnnZstdBundle.VERSION)
        assertEquals(18, QnnZstdBundle.FILES.size)
        assertEquals(18, QnnZstdBundle.FILES.toSet().size)
        assertTrue(QnnZstdBundle.ORT_QNN_PROVIDER_FILE in QnnZstdBundle.FILES)
        assertTrue(QnnZstdBundle.QNN_HTP_FILE in QnnZstdBundle.FILES)
    }
}
