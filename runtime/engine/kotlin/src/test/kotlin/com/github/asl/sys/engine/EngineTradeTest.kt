package com.github.asl.sys.engine

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class EngineTradeTest {
    @Test
    fun closeBeforeStartPreventsDaemonStartup() = runBlocking {
        val starts = AtomicInteger(0)
        val stops = AtomicInteger(0)
        val lifecycle = EngineTrade.DaemonLifecycle(
            startDaemon = {
                starts.incrementAndGet()
                "daemon"
            },
            stopDaemon = { stops.incrementAndGet() },
        )

        lifecycle.close()
        lifecycle.ensureStarted()

        assertEquals(0, starts.get())
        assertEquals(0, stops.get())
        assertTrue(lifecycle.ready.isCancelled)
    }

    @Test
    fun closeWaitsForInFlightStartupAndStopBeforeReturning() = runBlocking(Dispatchers.Default) {
        val startEntered = CompletableDeferred<Unit>()
        val allowStartFinish = CompletableDeferred<Unit>()
        val stopEntered = CompletableDeferred<Unit>()
        val allowStopFinish = CompletableDeferred<Unit>()
        val stopFinished = AtomicBoolean(false)
        val stopCount = AtomicInteger(0)

        val lifecycle = EngineTrade.DaemonLifecycle(
            startDaemon = {
                startEntered.complete(Unit)
                allowStartFinish.await()
                "daemon"
            },
            stopDaemon = {
                stopCount.incrementAndGet()
                stopEntered.complete(Unit)
                allowStopFinish.await()
                stopFinished.set(true)
            },
        )

        val startup = launch { lifecycle.ensureStarted() }
        startEntered.await()

        val closing = async { lifecycle.close() }
        allowStartFinish.complete(Unit)
        stopEntered.await()

        assertFalse("close() must not return before stopDaemon completes", closing.isCompleted)
        allowStopFinish.complete(Unit)

        closing.await()
        startup.join()
        assertTrue(stopFinished.get())
        assertEquals(1, stopCount.get())
    }

    @Test
    fun closeAfterStartupFailureCompletesCleanlyWithoutStopping() = runBlocking {
        val stops = AtomicInteger(0)
        val lifecycle = EngineTrade.DaemonLifecycle<String>(
            startDaemon = { throw IllegalStateException("dockerd boot failed") },
            stopDaemon = { stops.incrementAndGet() },
        )

        val err = runCatching { lifecycle.ensureStarted() }.exceptionOrNull()
        assertTrue(err is IllegalStateException)

        lifecycle.close()
        assertEquals(0, stops.get())
    }

    @Test
    fun closeAfterStartupSuccessStopsDaemonOnce() = runBlocking {
        val stopped = mutableListOf<String>()
        val lifecycle = EngineTrade.DaemonLifecycle(
            startDaemon = { "daemon-1" },
            stopDaemon = { stopped += it },
        )

        lifecycle.ensureStarted()
        assertEquals("daemon-1", lifecycle.ready.await())

        lifecycle.close()
        lifecycle.close()
        assertEquals(listOf("daemon-1"), stopped)
    }
}
