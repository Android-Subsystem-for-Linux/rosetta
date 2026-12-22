package com.github.asl.foundation.os

import java.util.concurrent.Callable
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class MainScheduledExecutorTest {
    private class FakeDelayTimer {
        data class Entry(
            val delayMs: Long,
            val action: Runnable,
            val cancelled: AtomicBoolean = AtomicBoolean(false),
        )

        val entries = CopyOnWriteArrayList<Entry>()

        val driver = MainScheduledExecutor.DelayTimer { delayMs, action ->
            val entry = Entry(delayMs, action)
            entries += entry
            { entry.cancelled.set(true) }
        }

        fun fireNext(): Boolean {
            val pending = entries.firstOrNull { !it.cancelled.get() } ?: return false
            entries.remove(pending)
            pending.action.run()
            return true
        }
    }

    @Test
    fun defaultSchedulerDispatchesOntoDefaultDispatcherWorker() {
        val scheduler = MainScheduledExecutor()
        val workerName = AtomicReference<String?>()
        val callableFuture = scheduler.schedule(
            Callable {
                workerName.set(Thread.currentThread().name)
                "ok"
            },
            25,
            TimeUnit.MILLISECONDS,
        )

        assertEquals("ok", callableFuture.get(5, TimeUnit.SECONDS))
        val name = checkNotNull(workerName.get())
        assertNotEquals(Thread.currentThread().name, name)
        assertTrue(
            "Expected task on Dispatchers.Default worker, got $name",
            name.startsWith("DefaultDispatcher-worker"),
        )

        scheduler.shutdown()
        assertTrue(scheduler.awaitTermination(5, TimeUnit.SECONDS))
        assertTrue(scheduler.isTerminated)
    }

    @Test
    fun cancelBeforeFireRemovesPendingTimerAndSkipsExecution() {
        val fakeTimer = FakeDelayTimer()
        val executed = AtomicBoolean(false)
        val scheduler = MainScheduledExecutor(fakeTimer.driver, Executor { it.run() })

        val future = scheduler.schedule(Runnable { executed.set(true) }, 500, TimeUnit.MILLISECONDS)
        assertEquals(1, fakeTimer.entries.size)
        assertEquals(500L, fakeTimer.entries.single().delayMs)

        assertTrue(future.cancel(false))
        assertTrue(future.isCancelled)
        assertTrue(fakeTimer.entries.single().cancelled.get())
        // Even if the timer fires concurrently after cancel, the task must not execute.
        fakeTimer.entries.single().action.run()
        assertFalse(executed.get())

        scheduler.shutdown()
        assertTrue(scheduler.isTerminated)
    }

    @Test
    fun periodicTasksRescheduleUntilCancelledOrFailed() {
        val fakeTimer = FakeDelayTimer()
        val runs = AtomicInteger(0)
        val scheduler = MainScheduledExecutor(fakeTimer.driver, Executor { it.run() })

        val fixedDelay = scheduler.scheduleWithFixedDelay(
            { runs.incrementAndGet() },
            100,
            250,
            TimeUnit.MILLISECONDS,
        )
        assertEquals(100L, fakeTimer.entries.single().delayMs)
        assertTrue(fakeTimer.fireNext())
        assertEquals(1, runs.get())
        assertEquals(250L, fakeTimer.entries.single().delayMs)

        assertTrue(fakeTimer.fireNext())
        assertEquals(2, runs.get())
        assertTrue(fixedDelay.cancel(false))
        assertTrue(fakeTimer.entries.single().cancelled.get())

        val failingRuns = AtomicInteger(0)
        val failing = scheduler.scheduleAtFixedRate(
            {
                if (failingRuns.incrementAndGet() == 2) {
                    error("boom")
                }
            },
            50,
            50,
            TimeUnit.MILLISECONDS,
        )
        fakeTimer.entries.removeAll { it.cancelled.get() }
        assertTrue(fakeTimer.fireNext())
        assertEquals(1, failingRuns.get())
        assertFalse(failing.isDone)

        assertTrue(fakeTimer.fireNext())
        assertEquals(2, failingRuns.get())
        assertTrue(failing.isDone)
        assertTrue(fakeTimer.entries.none { !it.cancelled.get() })
        assertThrows(ExecutionException::class.java) { failing.get(1, TimeUnit.SECONDS) }

        scheduler.shutdown()
        assertTrue(scheduler.isTerminated)
    }

    @Test
    fun shutdownAndShutdownNowFollowLifecycleContract() {
        val fakeTimer = FakeDelayTimer()
        val started = CountDownLatch(1)
        val release = CountDownLatch(1)
        val scheduler = MainScheduledExecutor(
            fakeTimer.driver,
            Executor { task ->
                val t = Thread(task, "test-worker")
                t.isDaemon = true
                t.start()
            },
        )

        val immediate = scheduler.submit {
            started.countDown()
            release.await(5, TimeUnit.SECONDS)
        }
        assertTrue(started.await(5, TimeUnit.SECONDS))

        scheduler.schedule(Runnable {}, 10, TimeUnit.SECONDS)
        val drained = scheduler.shutdownNow()
        assertEquals(1, drained.size)
        assertTrue(scheduler.isShutdown)
        assertFalse(scheduler.isTerminated)
        assertTrue(fakeTimer.entries.single().cancelled.get())
        assertThrows(RejectedExecutionException::class.java) {
            scheduler.schedule(Runnable {}, 1, TimeUnit.SECONDS)
        }

        release.countDown()
        immediate.get(5, TimeUnit.SECONDS)
        assertTrue(scheduler.awaitTermination(5, TimeUnit.SECONDS))
        assertTrue(scheduler.isTerminated)
    }
}
