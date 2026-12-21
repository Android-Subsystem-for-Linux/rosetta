package com.github.asl.process

import android.content.ContextWrapper
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import java.io.FileDescriptor
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.async
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import kotlinx.coroutines.yield
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class ManagedSessionTradeTest {
    private class StubLifecycleOwner : LifecycleOwner {
        override val lifecycle: Lifecycle
            get() = error("unused")
    }

    private class StubBinder : IBinder {
        override fun getInterfaceDescriptor(): String = "stub"

        override fun pingBinder(): Boolean = true

        override fun isBinderAlive(): Boolean = true

        override fun queryLocalInterface(descriptor: String): IInterface? = null

        override fun dump(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun dumpAsync(fd: FileDescriptor, args: Array<out String>?) = Unit

        override fun transact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean = false

        override fun linkToDeath(recipient: IBinder.DeathRecipient, flags: Int) = Unit

        override fun unlinkToDeath(recipient: IBinder.DeathRecipient, flags: Int): Boolean = true
    }

    private class FakeSession(
        initialIdle: Boolean = false,
        private val onClose: suspend () -> Unit = {},
    ) : ManagedSessionTrade.Session {
        var idleState: Boolean = initialIdle
        var idleQueries: Int = 0
            private set
        var closeCount: Int = 0
            private set

        override val isIdle: Boolean
            get() {
                idleQueries++
                return idleState
            }

        override suspend fun close() {
            closeCount++
            onClose()
        }
    }

    private class FakeTrade(
        environment: EmployeeEnvironment,
        private val opener: suspend () -> ManagedSessionTrade.Session,
    ) : ManagedSessionTrade<EmptyArgument, Unit>(EmptyArgument, environment) {
        override val endpoint: Unit = Unit

        override suspend fun openSession(): Session = opener()

        suspend fun awaitReadySession(): Session = awaitSession()
    }

    private fun testEnvironment(
        scope: CoroutineScope,
        onIdleStateChanged: () -> Unit = {},
    ): EmployeeEnvironment = EmployeeEnvironment(
        context = ContextWrapper(null),
        lifecycleOwner = StubLifecycleOwner(),
        launch = EmployeeLaunch(EmployeeId("emp-1"), TradeKey("demo"), EmptyArgument),
        scope = scope,
        trades = TradeFactoryRegistry(emptySet()),
        terminate = {},
        onIdleStateChanged = onIdleStateChanged,
    )

    @Test
    fun openAwaitIdleNotifyAndIdempotentClose() = runTest {
        var idleNotifications = 0
        val session = FakeSession(initialIdle = false)
        val openGate = CompletableDeferred<Unit>()
        val trade = FakeTrade(testEnvironment(this) { idleNotifications++ }) {
            openGate.await()
            session
        }

        assertTrue(trade.retainSelf)
        assertFalse(trade.isIdle)

        val waiter = async { trade.awaitReadySession() }
        val boundJob = launch { trade.bound() }
        runCurrent()
        assertFalse(waiter.isCompleted)
        assertEquals(0, idleNotifications)

        openGate.complete(Unit)
        boundJob.join()

        assertSame(session, waiter.await())
        assertEquals(1, idleNotifications)
        assertFalse(trade.isIdle)

        session.idleState = true
        assertTrue(trade.isIdle)
        val queriesBeforeClose = session.idleQueries

        trade.close()
        assertEquals(1, session.closeCount)
        assertFalse(trade.isIdle)
        assertEquals(queriesBeforeClose, session.idleQueries)

        trade.close()
        assertEquals(1, session.closeCount)
    }

    @Test
    fun openFailurePropagatesToConcurrentAndSubsequentAwaiters() = runTest {
        var idleNotifications = 0
        val openGate = CompletableDeferred<Unit>()
        val failure = IllegalStateException("open failed")
        val trade = FakeTrade(testEnvironment(this) { idleNotifications++ }) {
            openGate.await()
            throw failure
        }

        val waiter = async { runCatching { trade.awaitReadySession() } }
        val boundResult = async { runCatching { trade.bound() } }
        runCurrent()
        assertFalse(waiter.isCompleted)

        openGate.complete(Unit)
        val boundError = boundResult.await().exceptionOrNull()
        val waiterError = waiter.await().exceptionOrNull()
        val lateError = runCatching { trade.awaitReadySession() }.exceptionOrNull()
        assertTrue(boundError is IllegalStateException)
        assertEquals(failure.message, boundError?.message)
        assertTrue(waiterError is IllegalStateException)
        assertEquals(failure.message, waiterError?.message)
        assertTrue(lateError is IllegalStateException)
        assertEquals(failure.message, lateError?.message)
        assertFalse(trade.isIdle)
        assertEquals(0, idleNotifications)

        trade.close()
    }

    @Test
    fun closeRacingWithOpenClosesSessionInNonCancellable() = runTest {
        var idleNotifications = 0
        val openEntered = CompletableDeferred<Unit>()
        val openGate = CompletableDeferred<Unit>()
        var closedWhileActive = false
        val session = FakeSession(initialIdle = true) {
            // Suspend to verify NonCancellable keeps cleanup running even if bound() is cancelled.
            yield()
            closedWhileActive = currentCoroutineContext().isActive
        }
        val trade = FakeTrade(testEnvironment(this) { idleNotifications++ }) {
            openEntered.complete(Unit)
            withContext(NonCancellable) { openGate.await() }
            session
        }

        val waiter = async { runCatching { trade.awaitReadySession() } }
        val boundJob = launch { trade.bound() }
        openEntered.await()

        trade.close()
        boundJob.cancel()
        openGate.complete(Unit)
        boundJob.join()

        assertTrue(waiter.await().exceptionOrNull() is CancellationException)
        assertEquals(1, session.closeCount)
        assertTrue(closedWhileActive)
        assertEquals(0, idleNotifications)
        assertFalse(trade.isIdle)
    }

    @Test
    fun closeBeforeBoundSkipsOpeningSession() = runTest {
        var openCalls = 0
        val trade = FakeTrade(testEnvironment(this)) {
            openCalls++
            FakeSession()
        }

        trade.close()
        trade.bound()

        assertEquals(0, openCalls)
        assertFalse(trade.isIdle)
        try {
            trade.awaitReadySession()
            fail("Expected CancellationException after close()")
        } catch (_: CancellationException) {
            // Expected because close() cancelled the readiness gate.
        }
    }

    @Test
    fun singletonTradeFactoryConfiguresEmptyArgumentPolicy() {
        val defaultFactory = object : SingletonTradeFactory<Unit>(TradeKey("demo")) {
            override fun create(
                arguments: EmptyArgument,
                environment: EmployeeEnvironment,
            ): Trade<EmptyArgument, Unit> = error("unused")

            override fun asClient(binder: IBinder) = Unit

            override fun asBinder(endpoint: Unit, scope: CoroutineScope): IBinder = StubBinder()
        }
        val timedFactory = object : SingletonTradeFactory<Unit>(TradeKey("timed"), 60.seconds) {
            override fun create(
                arguments: EmptyArgument,
                environment: EmployeeEnvironment,
            ): Trade<EmptyArgument, Unit> = error("unused")

            override fun asClient(binder: IBinder) = Unit

            override fun asBinder(endpoint: Unit, scope: CoroutineScope): IBinder = StubBinder()
        }

        assertEquals(TradeKey("demo"), defaultFactory.key)
        assertEquals(EmptyArgument::class.java, defaultFactory.argumentsType)
        assertEquals(
            EmptyArgument,
            defaultFactory.decodeArguments(defaultFactory.encodeArguments(EmptyArgument)),
        )
        assertEquals(
            TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = null),
            defaultFactory.launchPolicy,
        )
        assertEquals(
            TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = 60.seconds),
            timedFactory.launchPolicy,
        )
    }
}
