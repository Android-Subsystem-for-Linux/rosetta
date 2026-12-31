package com.github.asl.foundation.os

import android.content.ContextWrapper
import android.content.pm.ApplicationInfo
import org.junit.Assert.assertEquals
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Test

class ProcessContextTest {
    private class StaticInfoContext(private val info: ApplicationInfo?) : ContextWrapper(null) {
        override fun getApplicationInfo(): ApplicationInfo? = info
    }

    @Test
    fun applicationResolvesViaActivityThreadAndCachesIdempotently() {
        val first = ProcessContext.application
        val second = ProcessContext.application
        assertSame(first, second)
    }

    @Test
    fun validateAssetNameAcceptsRelativePathsAndRejectsTraversal() {
        ProcessContext.validateAssetName("core.erofs")
        ProcessContext.validateAssetName("features/graphics.erofs")
        for (invalid in listOf("", "/", "../core.erofs", "a//b", "./core.erofs", "a/b\u0000c")) {
            assertThrows("Expected rejection for $invalid", IllegalArgumentException::class.java) {
                ProcessContext.validateAssetName(invalid)
            }
        }
    }

    @Test
    fun fingerprintSortsSplitsDeterministicallyAndLiveInfoFallsBackWhenPmUnavailable() {
        val unordered = appInfo("/base.apk", "/split_b.apk", "/split_a.apk")
        val ordered = appInfo("/base.apk", "/split_a.apk", "/split_b.apk")
        assertEquals(
            ProcessContext.formatFingerprint(ordered),
            ProcessContext.formatFingerprint(unordered),
        )
        assertEquals("/base.apk", ProcessContext.formatFingerprint(appInfo("/base.apk")))
        assertEquals("", ProcessContext.formatFingerprint(null))

        val fallback = StaticInfoContext(ordered)
        assertSame(ordered, ProcessContext.liveApplicationInfo(fallback))
    }

    private companion object {
        fun appInfo(sourceDir: String, vararg splits: String): ApplicationInfo =
            ApplicationInfo().apply {
                this.sourceDir = sourceDir
                splitSourceDirs = if (splits.isEmpty()) null else splits
            }
    }
}
