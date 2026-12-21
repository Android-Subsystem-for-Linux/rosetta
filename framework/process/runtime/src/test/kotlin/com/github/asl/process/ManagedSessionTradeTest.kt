package com.github.asl.process

import android.content.ContextWrapper
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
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

class ManagedSessionTradeTest {
    private class StubLifecycleOwner : LifecycleOwner {
        override val lifecycle: Lifecycle
            get() = error("unused")
    }

    @Test
    fun closeRacingWithBoundClosesOpenedSessionOnce() = runTest {
        val openEntered = CompletableDeferred<Unit>()
        val openGate = CompletableDeferred<Unit>()
        var closeCount = 0
        val session = object : ManagedSessionTrade.Session {
            override val isIdle: Boolean = true

            override suspend fun close() {
                closeCount++
            }
        }
        val env = EmployeeEnvironment(
            context = ContextWrapper(null),
            lifecycleOwner = StubLifecycleOwner(),
            launch = EmployeeLaunch(EmployeeId("emp-1"), TradeKey("demo"), EmptyArgument),
            scope = this,
            trades = TradeFactoryRegistry(emptySet()),
            terminate = {},
        )
        val trade = object : ManagedSessionTrade<EmptyArgument, Unit>(EmptyArgument, env) {
            override val endpoint: Unit = Unit

            override suspend fun openSession(): Session {
                openEntered.complete(Unit)
                withContext(NonCancellable) { openGate.await() }
                return session
            }

            suspend fun awaitReady(): Session = awaitSession()
        }

        val waiter = async { runCatching { trade.awaitReady() } }
        val boundJob = launch { trade.bound() }
        openEntered.await()

        trade.close()
        boundJob.cancel()
        openGate.complete(Unit)
        boundJob.join()

        assertTrue(waiter.await().exceptionOrNull() is CancellationException)
        assertEquals(1, closeCount)
        assertFalse(trade.isIdle)
    }
}
