package com.github.asl.foundation.os

import android.os.Looper
import androidx.test.ext.junit.runners.AndroidJUnit4
import java.util.concurrent.Callable
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith

@RunWith(AndroidJUnit4::class)
class DefaultScheduledExecutorTest {
    @Test
    fun delayedCallableExecutesOnDefaultDispatcherNotHandlerThreads() {
        val worker = AtomicReference<Thread?>()
        val future = DefaultScheduledExecutor.schedule(
            Callable {
                worker.set(Thread.currentThread())
                "done"
            },
            30,
            TimeUnit.MILLISECONDS,
        )

        assertEquals("done", future.get(5, TimeUnit.SECONDS))
        val thread = checkNotNull(worker.get())
        assertNotEquals(QueuedWork.looper.thread, thread)
        assertNotEquals(Looper.getMainLooper().thread, thread)
        assertTrue(
            "Expected Dispatchers.Default worker, got ${thread.name}",
            thread.name.startsWith("DefaultDispatcher-worker"),
        )
    }

    @Test
    fun cancelBeforeDelayPreventsExecution() {
        val runs = AtomicInteger(0)
        val future = DefaultScheduledExecutor.schedule(
            Runnable { runs.incrementAndGet() },
            150,
            TimeUnit.MILLISECONDS,
        )
        assertTrue(future.cancel(false))
        assertTrue(future.isCancelled)
        Thread.sleep(250)
        assertEquals(0, runs.get())
    }

    @Test
    fun periodicTaskRepeatsUntilCancelledOrFailed() {
        val tickLatch = CountDownLatch(2)
        val periodic = DefaultScheduledExecutor.scheduleWithFixedDelay(
            { tickLatch.countDown() },
            10,
            20,
            TimeUnit.MILLISECONDS,
        )
        assertTrue(tickLatch.await(5, TimeUnit.SECONDS))
        assertTrue(periodic.cancel(false))
        assertFalse(periodic.cancel(false))

        val failing = DefaultScheduledExecutor.scheduleAtFixedRate(
            { error("boom") },
            10,
            20,
            TimeUnit.MILLISECONDS,
        )
        assertThrows(ExecutionException::class.java) { failing.get(5, TimeUnit.SECONDS) }
        assertTrue(failing.isDone)
    }
}
