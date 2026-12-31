package com.github.asl.foundation.split

import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class SplitServiceCacheTest {
    @Test
    fun staticCacheReturnsValueWithoutLiveRefresh() {
        val value = listOf("a", "b")
        val cache = SplitServiceCache.static(value)
        assertFalse(cache.supportsLiveRefresh)
        assertSame(value, cache.get(checkLive = false))
        assertSame(value, cache.get(checkLive = true))
    }

    @Test
    fun dynamicCacheAvoidsLiveIpcOnHotHitAndReloadsWhenFingerprintChanges() {
        var inMem = "base"
        var live = "base"
        val liveChecks = AtomicInteger(0)
        val reloads = AtomicInteger(0)

        val cache = SplitServiceCache.dynamic(
            inMemoryFingerprint = { inMem },
            liveFingerprint = {
                liveChecks.incrementAndGet()
                live
            },
            loader = {
                val n = reloads.incrementAndGet()
                "snapshot-$n:$live"
            },
        )
        assertTrue(cache.supportsLiveRefresh)
        assertEquals(1, liveChecks.get())
        assertEquals(1, reloads.get())

        // Hot path skips liveFingerprint check when inMemoryFingerprint matches.
        assertEquals("snapshot-1:base", cache.get(checkLive = false))
        assertEquals(1, liveChecks.get())
        assertEquals(1, reloads.get())

        // Explicit checkLive=true with unchanged live fingerprint does not reload.
        assertEquals("snapshot-1:base", cache.get(checkLive = true))
        assertEquals(2, liveChecks.get())
        assertEquals(1, reloads.get())

        // Hot-installed Split changes live fingerprint: checkLive=true reloads once and caches.
        live = "base+splitA"
        assertEquals("snapshot-2:base+splitA", cache.get(checkLive = true))
        assertEquals(2, reloads.get())
        assertEquals("snapshot-2:base+splitA", cache.get(checkLive = false))
        assertEquals(2, reloads.get())

        // In-memory LoadedApk catches up: hot path detects inMem change and refreshes.
        inMem = "base+splitA"
        assertEquals("snapshot-3:base+splitA", cache.get(checkLive = false))
        assertEquals(3, reloads.get())
    }

    @Test
    fun dynamicCacheDeduplicatesConcurrentReloads() {
        val live = AtomicReference("base")
        val reloads = AtomicInteger(0)
        val cache = SplitServiceCache.dynamic(
            inMemoryFingerprint = { "base" },
            liveFingerprint = { live.get() },
            loader = { "v${reloads.incrementAndGet()}" },
        )
        assertEquals(1, reloads.get())

        live.set("base+splitB")
        val pool = Executors.newFixedThreadPool(4)
        try {
            val gate = CountDownLatch(1)
            val tasks = (0 until 4).map {
                pool.submit(
                    Callable {
                        gate.await()
                        cache.get(checkLive = true)
                    },
                )
            }
            gate.countDown()
            val results = tasks.map { it.get(5, TimeUnit.SECONDS) }
            assertEquals(2, reloads.get())
            results.forEach { assertEquals("v2", it) }
        } finally {
            pool.shutdownNow()
        }
    }
}
