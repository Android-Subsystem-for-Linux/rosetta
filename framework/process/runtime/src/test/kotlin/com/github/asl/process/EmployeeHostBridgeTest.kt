package com.github.asl.process

import android.content.pm.ServiceInfo
import android.os.IBinder
import android.os.IInterface
import android.os.Parcel
import com.github.asl.parcel.process.EmployeeId
import com.github.asl.parcel.process.EmployeeRequest
import com.github.asl.parcel.process.SpawnedEmployee
import com.github.asl.parcel.process.TradeKey
import java.io.FileDescriptor
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)
class EmployeeHostBridgeTest {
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

    private class RecordingHost(
        private val grantMask: Int = Int.MAX_VALUE,
        private val onAcquire: (suspend (IBinder, Int) -> Unit)? = null,
    ) : EmployeeHost {
        val acquired = mutableListOf<Pair<IBinder, Int>>()
        val released = mutableListOf<IBinder>()
        val activeTokens = linkedSetOf<IBinder>()

        override suspend fun spawn(request: EmployeeRequest): SpawnedEmployee = error("unused")

        override suspend fun ensureSingleton(trade: TradeKey): SpawnedEmployee = error("unused")

        override suspend fun stop(child: EmployeeId) = Unit

        override suspend fun exited(code: Int) = Unit

        override suspend fun acquireForegroundService(token: IBinder, typeMask: Int): Boolean {
            onAcquire?.invoke(token, typeMask)
            if ((typeMask and grantMask.inv()) != 0) return false
            acquired += token to typeMask
            activeTokens += token
            return true
        }

        override suspend fun releaseForegroundService(token: IBinder) {
            released += token
            activeTokens.remove(token)
        }
    }

    @Test
    fun earlyAcquireAwaitsInitialHostAndReplaysAcrossBossRestart() = runTest {
        val bridge = EmployeeHostBridge(tokenFactory = { StubBinder() })
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val cam = ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA

        var micRevoked = false
        var camRevoked = false

        // Acquire before first attachHost suspends until initial host arrives.
        val deferred = async {
            bridge.acquireForegroundService(mic) { micRevoked = true }
        }
        runCurrent()
        assertFalse(deferred.isCompleted)

        val host1 = RecordingHost()
        bridge.onHostAttached(host1)
        val micLease = deferred.await()
        assertNotNull(micLease)
        assertEquals(listOf(mic), host1.acquired.map { it.second })

        val camLease = bridge.acquireForegroundService(cam) { camRevoked = true }
        assertNotNull(camLease)

        // Boss restarts: new host accepts mic but rejects camera.
        val host2 = RecordingHost(grantMask = mic)
        bridge.onHostAttached(host2)
        assertEquals(listOf(mic), host2.acquired.map { it.second })
        assertFalse(micRevoked)
        assertTrue(camRevoked)

        // Shutdown releases all remaining active leases on latest host.
        bridge.releaseAll()
        assertEquals(1, host2.released.size)
    }

    @Test
    fun cancellationDuringAcquireReleasesLeakedToken() = runTest {
        val bridge = EmployeeHostBridge(tokenFactory = { StubBinder() })
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val entered = CompletableDeferred<Unit>()
        val gate = CompletableDeferred<Unit>()
        val host = RecordingHost(
            onAcquire = { _, _ ->
                entered.complete(Unit)
                gate.await()
            },
        )
        bridge.onHostAttached(host)

        val job = launch { bridge.acquireForegroundService(mic) }
        entered.await()
        job.cancel()
        runCurrent()

        assertEquals(1, host.released.size)
        bridge.releaseAll()
    }

    @Test
    fun acquireRetriesAcrossConsecutiveBossRestartsWithoutLeaking() = runTest {
        val bridge = EmployeeHostBridge(tokenFactory = { StubBinder() })
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val host1Entered = CompletableDeferred<Unit>()
        val host1Gate = CompletableDeferred<Unit>()
        val host2Entered = CompletableDeferred<Unit>()
        val host2Gate = CompletableDeferred<Unit>()

        val host1 = RecordingHost(
            onAcquire = { _, _ ->
                host1Entered.complete(Unit)
                host1Gate.await()
            },
        )
        val host2 = RecordingHost(
            onAcquire = { _, _ ->
                host2Entered.complete(Unit)
                host2Gate.await()
            },
        )
        val host3 = RecordingHost()

        bridge.onHostAttached(host1)
        val acquireDeferred = async { bridge.acquireForegroundService(mic) }
        host1Entered.await()

        // First Boss restart while acquire on host1 is still in flight.
        bridge.onHostAttached(host2)
        host1Gate.complete(Unit)
        host2Entered.await()

        // Second consecutive Boss restart before host2 acquire completes.
        bridge.onHostAttached(host3)
        host2Gate.complete(Unit)

        val lease = acquireDeferred.await()
        assertNotNull(lease)
        assertEquals(1, host1.released.size)
        assertEquals(1, host2.released.size)
        assertEquals(listOf(mic), host3.acquired.map { it.second })

        checkNotNull(lease).release()
        assertEquals(1, host3.released.size)
    }

    @Test
    fun concurrentReleaseDuringHostReplayReleasesReplayedToken() = runTest {
        val bridge = EmployeeHostBridge(tokenFactory = { StubBinder() })
        val mic = ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
        val host1 = RecordingHost()
        bridge.onHostAttached(host1)
        val lease = checkNotNull(bridge.acquireForegroundService(mic))

        val replayEntered = CompletableDeferred<Unit>()
        val replayGate = CompletableDeferred<Unit>()
        val host2 = RecordingHost(
            onAcquire = { _, _ ->
                replayEntered.complete(Unit)
                replayGate.await()
            },
        )

        val replayJob = launch { bridge.onHostAttached(host2) }
        replayEntered.await()
        lease.release()
        replayGate.complete(Unit)
        replayJob.join()

        assertEquals(1, host2.acquired.size)
        assertTrue(
            "Replayed token must not remain active on host2 after concurrent release()",
            host2.activeTokens.isEmpty(),
        )
        assertTrue(host2.released.contains(host2.acquired.single().first))
    }
}
