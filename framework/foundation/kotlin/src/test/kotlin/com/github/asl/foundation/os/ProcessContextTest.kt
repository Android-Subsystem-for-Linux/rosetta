package com.github.asl.foundation.os

import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.res.Resources
import java.io.FileNotFoundException
import java.io.IOException
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Test

class ProcessContextTest {
    private class FakeContext(
        @Volatile var info: ApplicationInfo? = appInfo("/base.apk"),
        private val pkg: String? = "com.example.test",
        private val createHandler: (String, Int) -> Context = { _, _ -> FakeContext() },
    ) : ContextWrapper(null) {
        val createCount = AtomicInteger(0)

        override fun getPackageName(): String? = pkg

        override fun getApplicationInfo(): ApplicationInfo? = info

        override fun createPackageContext(packageName: String, flags: Int): Context {
            createCount.incrementAndGet()
            return createHandler(packageName, flags)
        }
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

        val fallback = FakeContext(info = ordered)
        assertSame(ordered, ProcessContext.liveApplicationInfo(fallback))
    }

    @Test
    fun packageCacheCachesByFingerprintEvictsOnCatchUpAndUninstallAndHandlesError() {
        var live = appInfo("/base.apk")
        val liveCalls = AtomicInteger(0)
        var failCreate = false
        val app = FakeContext(
            info = appInfo("/base.apk"),
            createHandler = { _, _ ->
                if (failCreate) throw PackageManager.NameNotFoundException("missing")
                FakeContext()
            },
        )
        val cache = ProcessContext.PackageContextCache(
            isProcessApplication = { it === app },
            liveInfo = {
                liveCalls.incrementAndGet()
                live
            },
        )

        // Matching fingerprints: no createPackageContext.
        assertSame(app, cache.freshPackageContext(app))
        assertEquals(0, app.createCount.get())
        assertEquals(1, liveCalls.get())

        // Hot-installed Split A: 1 PM IPC, created once and cached.
        live = appInfo("/base.apk", "/split_a.apk")
        val ctxA = cache.freshPackageContext(app)
        assertNotSame(app, ctxA)
        assertEquals(2, liveCalls.get())
        assertEquals(1, app.createCount.get())
        assertSame(ctxA, cache.freshPackageContext(app))
        assertEquals(1, app.createCount.get())

        // Split B installed: rebuilds cache.
        live = appInfo("/base.apk", "/split_a.apk", "/split_b.apk")
        val ctxAB = cache.freshPackageContext(app)
        assertNotSame(ctxA, ctxAB)
        assertEquals(2, app.createCount.get())

        // LoadedApk catches up: evicts cache and returns app.
        app.info = live
        assertSame(app, cache.freshPackageContext(app))
        assertSame(app, cache.currentContext(app))

        // Split uninstalled/rolled back while cached: evicts stale context.
        app.info = appInfo("/base.apk")
        live = appInfo("/base.apk", "/split_a.apk")
        val ctxA2 = cache.freshPackageContext(app)
        assertSame(ctxA2, cache.currentContext(app))
        live = appInfo("/base.apk")
        assertSame(app, cache.freshPackageContext(app))
        assertSame(app, cache.currentContext(app))

        // NameNotFoundException while an older entry is cached evicts stale cache and returns app.
        live = appInfo("/base.apk", "/split_a.apk")
        val ctxStale = cache.freshPackageContext(app)
        assertSame(ctxStale, cache.currentContext(app))
        failCreate = true
        live = appInfo("/base.apk", "/split_c.apk")
        assertSame(app, cache.freshPackageContext(app))
        assertSame(app, cache.currentContext(app))
    }

    @Test
    fun packageCacheDeduplicatesConcurrentRefreshes() {
        val app = FakeContext(info = appInfo("/base.apk"))
        val live = appInfo("/base.apk", "/split_a.apk")
        val cache = ProcessContext.PackageContextCache(
            isProcessApplication = { it === app },
            liveInfo = { live },
        )
        val pool = Executors.newFixedThreadPool(4)
        try {
            val gate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        gate.await()
                        cache.freshPackageContext(app)
                    },
                )
            }
            gate.countDown()
            val results = tasks.map { it.get(5, TimeUnit.SECONDS) }
            assertEquals(1, app.createCount.get())
            results.forEach { assertSame(results.first(), it) }
        } finally {
            pool.shutdownNow()
        }
    }

    @Test
    fun withRefreshOnZeroIpcOnHitRefreshesOnceAndEvictsOnCatchUp() {
        var live = appInfo("/base.apk")
        val liveCalls = AtomicInteger(0)
        val refreshedCtx = FakeContext()
        val app = FakeContext(
            info = appInfo("/base.apk"),
            createHandler = { _, _ -> refreshedCtx },
        )
        val cache = ProcessContext.PackageContextCache(
            isProcessApplication = { it === app },
            liveInfo = {
                liveCalls.incrementAndGet()
                live
            },
        )

        // Hot hit and non-target exception: zero PM IPC, zero createPackageContext.
        assertEquals("ok", cache.withRefreshOn<FileNotFoundException, _>(app) { "ok" })
        val otherIo = IOException("unrelated")
        assertSame(
            otherIo,
            assertThrows(IOException::class.java) {
                cache.withRefreshOn<FileNotFoundException, Unit>(app) { throw otherIo }
            },
        )
        assertEquals(0, liveCalls.get())
        assertEquals(0, app.createCount.get())

        // Genuine miss when inMem == live: zero createPackageContext, rethrows original exception.
        val missingAsset = FileNotFoundException("absent")
        assertSame(
            missingAsset,
            assertThrows(FileNotFoundException::class.java) {
                cache.withRefreshOn<FileNotFoundException, Unit>(app) { throw missingAsset }
            },
        )
        val missingRes = Resources.NotFoundException("absent")
        assertSame(
            missingRes,
            assertThrows(Resources.NotFoundException::class.java) {
                cache.withRefreshOn<Resources.NotFoundException, Unit>(app) { throw missingRes }
            },
        )
        assertEquals(0, app.createCount.get())

        // Hot-installed Split A: first miss refreshes once; subsequent call hits cache with 0 PM IPC.
        live = appInfo("/base.apk", "/split_a.apk")
        val liveBeforeMiss = liveCalls.get()
        val loaded = cache.withRefreshOn<Resources.NotFoundException, String>(app) { ctx ->
            if (ctx === app) throw Resources.NotFoundException("stale")
            "from-split-a"
        }
        assertEquals("from-split-a", loaded)
        assertEquals(liveBeforeMiss + 1, liveCalls.get())
        assertEquals(1, app.createCount.get())

        val liveAfterMiss = liveCalls.get()
        assertSame(refreshedCtx, cache.withRefreshOn<FileNotFoundException, Context>(app) { it })
        assertEquals(liveAfterMiss, liveCalls.get())

        // Genuine miss while cached: rethrows without creating another package context.
        val stillMissing = FileNotFoundException("still-absent")
        assertSame(
            stillMissing,
            assertThrows(FileNotFoundException::class.java) {
                cache.withRefreshOn<FileNotFoundException, Unit>(app) { throw stillMissing }
            },
        )
        assertEquals(1, app.createCount.get())

        // LoadedApk catch-up evicts cached entry via CAS with zero PM IPC.
        val liveBeforeCatchUp = liveCalls.get()
        app.info = live
        assertSame(app, cache.currentContext(app))
        assertEquals(liveBeforeCatchUp, liveCalls.get())
    }

    @Test
    fun nonProcessContextDoesNotReadOrPolluteGlobalCache() {
        val live = appInfo("/base.apk", "/split_a.apk")
        val appRefreshed = FakeContext()
        val app = FakeContext(
            info = appInfo("/base.apk"),
            createHandler = { _, _ -> appRefreshed },
        )
        val cache = ProcessContext.PackageContextCache(
            isProcessApplication = { it === app },
            liveInfo = { live },
        )
        assertSame(appRefreshed, cache.freshPackageContext(app))

        val isolatedRefreshed = FakeContext()
        val isolated = FakeContext(
            info = appInfo("/base.apk"),
            createHandler = { _, _ -> isolatedRefreshed },
        )
        assertSame(isolated, cache.currentContext(isolated))
        val result = cache.withRefreshOn<FileNotFoundException, Context>(isolated) { ctx ->
            if (ctx === isolated) throw FileNotFoundException("stale")
            ctx
        }
        assertSame(isolatedRefreshed, result)
        assertSame(appRefreshed, cache.currentContext(app))
    }

    private companion object {
        fun appInfo(sourceDir: String, vararg splits: String): ApplicationInfo =
            ApplicationInfo().apply {
                this.sourceDir = sourceDir
                splitSourceDirs = if (splits.isEmpty()) null else splits
            }
    }
}
