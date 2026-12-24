package com.github.asl.foundation.io

import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ZstdBundlesTest {
    private class StubBundle(
        override val id: String,
        override val version: String,
        override val requiredFiles: Collection<String>,
        private val applicable: Boolean = true,
    ) : ZstdBundle {
        override val assetPath: String = "$id.tar.zst"

        override fun isApplicable(): Boolean = applicable
    }

    @Test
    fun extractsApplicableBundlesSkipsOnReadyRecoversIsolatesFailureAndPrunesOrphans() =
        runBlocking {
            val root = Files.createTempDirectory("zstd-bundles-test-").toFile()
            try {
                val staleVersion = File(File(root, "qnn"), "1.0").apply { mkdirs() }
                File(staleVersion, "libold.so").writeText("old")
                val orphanBundle = File(File(root, "removed-split"), "1.0").apply { mkdirs() }
                File(orphanBundle, "libgone.so").writeText("gone")

                val qnn = StubBundle("qnn", "2.0", listOf("liba.so"))
                val broken = StubBundle("broken", "1.0", listOf("libbad.so"))
                val skipped = StubBundle("skipped", "1.0", listOf("libskip.so"), applicable = false)
                val extracts = AtomicInteger(0)

                val runExtract: suspend () -> Unit = {
                    ZstdBundles.extractAll(root, listOf(qnn, broken, skipped)) { bundle, destDir ->
                        if (bundle.id == "broken") throw IOException("simulated ENOSPC")
                        extracts.incrementAndGet()
                        File(destDir, "liba.so").writeText("payload")
                    }
                }

                // First run: extracts qnn, skips inapplicable, isolates failure, prunes stale/orphan.
                runExtract()
                val qnnDir = requireNotNull(ZstdBundles.readyDir(root, qnn))
                assertEquals(1, extracts.get())
                assertNull(ZstdBundles.readyDir(root, broken))
                assertNull(ZstdBundles.readyDir(root, skipped))
                assertFalse(staleVersion.exists())
                assertFalse(orphanBundle.exists())

                // Second run: hits .ready fast path for qnn without re-extracting.
                runExtract()
                assertEquals(1, extracts.get())

                // Missing or empty member invalidates fast path and recovers cleanly.
                val libFile = File(qnnDir, "liba.so")
                libFile.writeBytes(ByteArray(0))
                runExtract()
                assertEquals(2, extracts.get())
                assertTrue(libFile.length() > 0L)
            } finally {
                root.deleteRecursively()
            }
        }

    @Test
    fun concurrentExtractAllExtractsEachBundleOnce() = runBlocking {
        val root = Files.createTempDirectory("zstd-bundles-conc-").toFile()
        try {
            val bundle = StubBundle("qnn", "2.0", listOf("liba.so"))
            val extracts = AtomicInteger(0)
            (0 until 4).map {
                async {
                    ZstdBundles.extractAll(root, listOf(bundle)) { _, destDir ->
                        extracts.incrementAndGet()
                        File(destDir, "liba.so").writeText("concurrent")
                    }
                }
            }.awaitAll()
            assertEquals(1, extracts.get())
            assertTrue(ZstdBundles.readyDir(root, bundle) != null)
        } finally {
            root.deleteRecursively()
        }
    }
}
