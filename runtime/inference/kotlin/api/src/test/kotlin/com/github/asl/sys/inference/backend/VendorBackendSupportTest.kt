package com.github.asl.sys.inference.backend

import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class VendorBackendSupportTest {
    @Test
    fun readyMarkerAndStaleVersionPruningWorkDeterministically() {
        val root = Files.createTempDirectory("vendor-backend-test-").toFile()
        try {
            val oldDir = root.resolve("2.50.0").apply { mkdirs() }
            oldDir.resolve("stale.so").writeText("old")
            val curDir = root.resolve("2.53.0").apply { mkdirs() }
            curDir.resolve("keep.so").writeText("new")

            VendorBackendSupport.pruneStaleSiblings(root, keepName = "2.53.0")
            assertFalse(oldDir.exists())
            assertTrue(curDir.resolve("keep.so").isFile)

            assertFalse(VendorBackendSupport.isReady(curDir, "v2.53.0-v68"))
            VendorBackendSupport.markReady(curDir, "v2.53.0-v68")
            assertTrue(VendorBackendSupport.isReady(curDir, "v2.53.0-v68"))
            assertFalse(VendorBackendSupport.isReady(curDir, "v2.53.0-v75"))

            val orphan = curDir.resolve(".deadbeef.tmp.42.0.ctx.onnx").apply { writeText("tmp") }
            val valid = curDir.resolve("deadbeef.ctx.onnx").apply { writeText("ok") }
            VendorBackendSupport.sweepOrphanTempFiles(curDir)
            assertFalse(orphan.exists())
            assertTrue(valid.isFile)
        } finally {
            root.deleteRecursively()
        }
    }

    @Test
    fun preparedBackendDefaultsCacheDirEmpty() {
        val spec = PreparedBackend(
            id = "neuropilot",
            epName = "NeuroPilotExecutionProvider",
            libraryPath = "/vendor/lib.so",
            priority = 90,
        )
        assertEquals("", spec.epContextCacheDir)
    }
}
