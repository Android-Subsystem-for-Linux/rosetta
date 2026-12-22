package com.github.asl.foundation.os

import java.lang.ref.Reference
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SystemCleanerTest {
    @Test
    fun explicitCleanRunsActionOnceAndIsIdempotent() {
        val cleaner = SystemCleaner.FallbackCleaner()
        val target = Any()
        val runs = AtomicInteger(0)

        val cleanable = cleaner.register(target) { runs.incrementAndGet() }
        assertEquals(1, cleaner.activeCountForTest)
        assertEquals(0, runs.get())

        cleanable.clean()
        assertEquals(1, runs.get())
        assertEquals(0, cleaner.activeCountForTest)

        cleanable.clean()
        assertEquals(1, runs.get())
        assertEquals(0, cleaner.activeCountForTest)
        Reference.reachabilityFence(target)
    }

    @Test
    fun unreferencedObjectDrainsViaGcSentinelOnIoDispatcher() {
        val cleaner = SystemCleaner.FallbackCleaner()
        val runs = AtomicInteger(0)
        val latch = CountDownLatch(1)
        val cleanupThread = AtomicReference<Thread?>()

        registerUnreferenced(cleaner) {
            runs.incrementAndGet()
            cleanupThread.set(Thread.currentThread())
            latch.countDown()
        }

        assertTrue("Expected GC sentinel to drain ReferenceQueue", awaitLatchWithGc(latch))
        assertEquals(1, runs.get())
        assertEquals(0, cleaner.activeCountForTest)

        val worker = checkNotNull(cleanupThread.get())
        assertNotEquals(Thread.currentThread(), worker)
        assertFalse(
            "Cleanup action must not execute on JVM Finalizer thread: ${worker.name}",
            worker.name.contains("Finalizer", ignoreCase = true),
        )
        assertTrue(
            "Expected cleanup on Dispatchers.IO worker, got ${worker.name}",
            worker.name.startsWith("DefaultDispatcher-worker"),
        )
    }

    @Test
    fun idleCleanerAutoDisarmsAndRearms() = runBlocking {
        val cleaner = SystemCleaner.FallbackCleaner()
        assertFalse(cleaner.isArmedForTest)

        val target = Any()
        val cleanable = cleaner.register(target) {}
        assertTrue(cleaner.isArmedForTest)

        cleanable.clean()
        assertEquals(0, cleaner.activeCountForTest)
        Reference.reachabilityFence(target)

        assertTrue(
            "Expected idle cleaner to disarm after GC",
            awaitConditionWithGc { !cleaner.isArmedForTest },
        )
        assertFalse(cleaner.isArmedForTest)

        // Verify re-arming works cleanly after disarming.
        val latch = CountDownLatch(1)
        registerUnreferenced(cleaner) { latch.countDown() }
        assertTrue(
            "Expected re-armed cleaner to drain ReferenceQueue",
            awaitLatchWithGc(latch),
        )
        assertTrue(
            "Expected re-armed cleaner to disarm when idle again",
            awaitConditionWithGc { !cleaner.isArmedForTest },
        )
    }

    @Test
    fun cleanupExceptionDoesNotKillSubsequentCleanups() {
        val cleaner = SystemCleaner.FallbackCleaner()

        val explicitTarget = Any()
        val explicitThrowing = cleaner.register(explicitTarget) {
            error("explicit cleanup failure")
        }
        explicitThrowing.clean()
        assertEquals(0, cleaner.activeCountForTest)
        Reference.reachabilityFence(explicitTarget)

        val firstSurvivorLatch = CountDownLatch(1)
        val runs = AtomicInteger(0)
        registerUnreferenced(cleaner) {
            error("gc cleanup failure")
        }
        registerUnreferenced(cleaner) {
            runs.incrementAndGet()
            firstSurvivorLatch.countDown()
        }
        assertTrue(
            "Expected non-throwing cleanup to run despite throwing sibling",
            awaitLatchWithGc(firstSurvivorLatch),
        )
        assertEquals(1, runs.get())

        val followUpLatch = CountDownLatch(1)
        registerUnreferenced(cleaner) {
            runs.incrementAndGet()
            followUpLatch.countDown()
        }
        assertTrue(
            "Expected drain loop to remain healthy after throwing cleanup",
            awaitLatchWithGc(followUpLatch),
        )
        assertEquals(2, runs.get())
    }

    @Test
    fun systemCleanerRegisterEndToEndWorksUnderMockableAndroidJar() {
        val explicitTarget = Any()
        val explicitRuns = AtomicInteger(0)
        val cleanable = SystemCleaner.register(explicitTarget) { explicitRuns.incrementAndGet() }
        cleanable.clean()
        cleanable.clean()
        assertEquals(1, explicitRuns.get())
        Reference.reachabilityFence(explicitTarget)

        val gcLatch = CountDownLatch(1)
        val gcRuns = AtomicInteger(0)
        registerUnreferencedOnSystemCleaner {
            gcRuns.incrementAndGet()
            gcLatch.countDown()
        }
        assertTrue(
            "Expected SystemCleaner.register to reclaim unreferenced object",
            awaitLatchWithGc(gcLatch),
        )
        assertEquals(1, gcRuns.get())
    }

    private fun registerUnreferenced(cleaner: SystemCleaner.Cleaner, action: Runnable) {
        cleaner.register(Any(), action)
    }

    private fun registerUnreferencedOnSystemCleaner(action: Runnable) {
        SystemCleaner.register(Any(), action)
    }

    private fun awaitLatchWithGc(latch: CountDownLatch): Boolean {
        repeat(GC_RETRY_LIMIT) {
            triggerGc()
            if (latch.await(GC_POLL_MS, TimeUnit.MILLISECONDS)) {
                return true
            }
        }
        return false
    }

    private suspend fun awaitConditionWithGc(condition: () -> Boolean): Boolean {
        repeat(GC_RETRY_LIMIT) {
            triggerGc()
            if (condition()) {
                return true
            }
            delay(GC_POLL_MS.milliseconds)
        }
        return condition()
    }

    // Required to trigger PhantomReference and GcSentinel reclamation deterministically in tests.
    @Suppress("ExplicitGarbageCollectionCall")
    private fun triggerGc() {
        System.gc()
    }

    private companion object {
        const val GC_RETRY_LIMIT = 60
        const val GC_POLL_MS = 50L
    }
}
