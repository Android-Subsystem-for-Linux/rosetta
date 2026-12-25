package com.github.asl.process

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ManagedSessionGateTest {
    @Test
    fun closeRacingWithOpenClosesOpenedSessionOnce() = runTest {
        val openEntered = CompletableDeferred<Unit>()
        val openGate = CompletableDeferred<Unit>()
        var closeCount = 0
        val session = object : ManagedSessionService.Session {
            override val isIdle: Boolean = true

            override suspend fun close() {
                closeCount++
            }
        }
        val gate = ManagedSessionGate(
            logTag = "ManagedSessionGateTest",
            ownerName = "DemoService",
            onOpened = {},
        )

        val waiter = async { runCatching { gate.await() } }
        val openJob = launch {
            gate.open {
                openEntered.complete(Unit)
                withContext(NonCancellable) { openGate.await() }
                session
            }
        }
        openEntered.await()

        gate.close()
        openJob.cancel()
        openGate.complete(Unit)
        openJob.join()

        assertTrue(waiter.await().exceptionOrNull() is CancellationException)
        assertEquals(1, closeCount)
        assertFalse(gate.isIdle)
    }
}
