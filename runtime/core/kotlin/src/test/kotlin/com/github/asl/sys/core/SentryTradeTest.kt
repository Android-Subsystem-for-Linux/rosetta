package com.github.asl.sys.core

import android.os.Binder
import android.os.IBinder
import com.github.asl.binder.BinderProxy
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeHost
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test

class SentryTradeTest {
    private class StubEmployeeHost(private val onExited: suspend (Int) -> Unit) : EmployeeHost {
        override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee =
            error("unexpected spawn")

        override suspend fun ensureSingleton(trade: TradeKey): SpawnedEmployee =
            error("unexpected ensureSingleton")

        override suspend fun stop(child: EmployeeId) = Unit

        override suspend fun exited(code: Int) = onExited(code)

        override suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean =
            false

        override suspend fun releaseForegroundService(token: IBinder) = Unit
    }

    private class FakeListener(private val recorded: CopyOnWriteArrayList<Int>) :
        SentryListener,
        BinderProxy {
        override val binder: IBinder = Binder()

        override fun onExit(code: Int) {
            recorded.add(code)
        }
    }

    @Test
    fun awaitReportTriggersFallbackWhenWaitDoneRacesAheadOfCallback() = runBlocking(
        Dispatchers.Default,
    ) {
        val reportStarted = CompletableDeferred<Unit>()
        val allowFinish = CompletableDeferred<Unit>()
        val reportedCodes = CopyOnWriteArrayList<Int>()
        val listenerCodes = CopyOnWriteArrayList<Int>()
        val reportFinished = AtomicBoolean(false)

        val host = StubEmployeeHost { code ->
            reportedCodes.add(code)
            reportStarted.complete(Unit)
            allowFinish.await()
            reportFinished.set(true)
        }
        val coordinator = SentryTrade.ExitCoordinator(this, { host })
        coordinator.addListener(FakeListener(listenerCodes))

        // Simulate DestroySubcontainer unblocking waitDone() before ContainerExited(7) arrives.
        val waiting = async { coordinator.awaitReport { 7 } }
        reportStarted.await()

        // Late ContainerExited(7) callback deduplicates against the fallback job.
        val lateJob = coordinator.reportExit(7)
        val duplicateJob = coordinator.reportExit(99)
        assertSame(lateJob, duplicateJob)
        assertFalse(
            "awaitReport must wait for host.exited() before terminating",
            waiting.isCompleted,
        )

        allowFinish.complete(Unit)
        waiting.await()

        assertTrue(reportFinished.get())
        assertEquals(listOf(7), reportedCodes.toList())
        assertEquals(listOf(7), listenerCodes.toList())

        // Listeners added after exit still receive the recorded exit code immediately.
        val lateListenerCodes = CopyOnWriteArrayList<Int>()
        coordinator.addListener(FakeListener(lateListenerCodes))
        assertEquals(listOf(7), lateListenerCodes.toList())
    }

    @Test
    fun awaitReportSkipsWhenNotStoppedAndNoExitReported() = runBlocking {
        val reportedCodes = CopyOnWriteArrayList<Int>()
        val host = StubEmployeeHost { reportedCodes.add(it) }
        val coordinator = SentryTrade.ExitCoordinator(this, { host })

        coordinator.awaitReport { null }
        assertTrue(reportedCodes.isEmpty())
    }
}
