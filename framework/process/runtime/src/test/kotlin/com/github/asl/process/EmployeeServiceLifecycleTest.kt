package com.github.asl.process

import android.content.ContextWrapper
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import android.os.Parcelable
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeLaunch
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.TradeKey
import java.io.FileDescriptor
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class EmployeeServiceLifecycleTest {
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

    private class StubLifecycleOwner : LifecycleOwner {
        override val lifecycle: Lifecycle
            get() = error("unused")
    }

    private object StubArgs : Parcelable {
        override fun describeContents(): Int = 0

        override fun writeToParcel(dest: Parcel, flags: Int) = Unit
    }

    private class RecordingHost : EmployeeHost {
        val acquiredMasks = mutableListOf<Int>()

        override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee = error("unused")

        override suspend fun ensureSingleton(trade: TradeKey): SpawnedEmployee = error("unused")

        override suspend fun stop(child: EmployeeId) = Unit

        override suspend fun exited(code: Int) = Unit

        override suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean {
            acquiredMasks += typeMask
            return true
        }

        override suspend fun releaseForegroundService(token: IBinder) = Unit
    }

    @Test
    fun boundCallingAcquireForegroundServiceDoesNotDeadlockConnectAndAttachHost() = runTest {
        val bridge = EmployeeHostBridge(tokenFactory = { StubBinder() })
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val events = mutableListOf<String>()
        val boundEntered = CompletableDeferred<Unit>()
        var acquiredLease: ForegroundLease? = null

        val env = EmployeeEnvironment(
            context = ContextWrapper(null),
            lifecycleOwner = StubLifecycleOwner(),
            launch = EmployeeLaunch(EmployeeId("emp-1"), TradeKey("demo"), StubArgs),
            scope = this,
            trades = TradeFactoryRegistry(emptySet()),
            terminate = {},
            hostBridge = bridge,
        )
        val trade = object : Trade<StubArgs, IBinder>(StubArgs, env) {
            override val endpoint: IBinder = StubBinder()

            override suspend fun bound() {
                events += "bound:start"
                boundEntered.complete(Unit)
                acquiredLease = environment.acquireForegroundService(mic)
                events += "bound:done"
            }

            override suspend fun attachHost(host: EmployeeHost) {
                events += "attachHost"
            }

            override suspend fun close() = Unit
        }

        val lifecycle = EmployeeService.TradeLifecycle(
            scope = this,
            hostBridge = bridge,
            isEnding = { false },
            instantiate = {
                EmployeeService.BoundTrade(trade, trade.endpoint, TradeLaunchPolicy.OnDemand)
            },
            onBound = { events += "onBound" },
        )

        // EmployeeManager calls connect() first, then attachHost(). connect() must return
        // immediately so attachHost() can unblock acquireForegroundService() inside bound().
        val connected = lifecycle.connect()
        assertEquals(trade.endpoint, connected.endpointBinder)
        boundEntered.await()

        val host = RecordingHost()
        lifecycle.attachHost(host)

        assertNotNull(acquiredLease)
        assertEquals(listOf(mic), host.acquiredMasks)
        assertEquals(listOf("bound:start", "bound:done", "onBound", "attachHost"), events)
        lifecycle.cancelAndJoin()
        bridge.releaseAll()
    }

    @Test
    fun idleTimerRevalidatesIdleStateAndGenerationBeforeTerminating() = runTest {
        var idle = true
        val fired = mutableListOf<Duration>()
        val controller = EmployeeService.IdleTimerController(
            scope = this,
            isEnding = { false },
            onTimeout = { fired += it },
        )
        controller.configure(5.seconds)
        controller.refresh { idle }

        // Trade becomes active right before timeout elapses; even if refresh() wasn't called yet
        // or raced with expiry, the synchronized re-check must prevent terminating an active trade.
        advanceTimeBy(4.seconds)
        idle = false
        advanceTimeBy(2.seconds)
        runCurrent()
        assertTrue(fired.isEmpty())

        // Becoming idle again starts a fresh timer that fires once the full timeout elapses.
        idle = true
        controller.refresh { idle }
        advanceTimeBy(4.seconds)
        runCurrent()
        assertFalse(fired.isNotEmpty())

        advanceTimeBy(1.seconds)
        runCurrent()
        assertEquals(listOf(5.seconds), fired)
        controller.cancel()
    }
}
