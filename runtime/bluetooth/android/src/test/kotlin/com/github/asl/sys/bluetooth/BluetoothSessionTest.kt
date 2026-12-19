package com.github.asl.sys.bluetooth

import com.github.asl.proto.bluetooth.AdapterInfo
import com.github.asl.proto.bluetooth.ClientSignal
import com.github.asl.proto.bluetooth.DeviceFound
import com.github.asl.proto.bluetooth.DiscoveryRequest
import com.github.asl.proto.bluetooth.HostEvent
import com.github.asl.proto.bluetooth.SessionHello
import com.github.asl.proto.bluetooth.UuidList
import com.google.protobuf.Empty
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.consumeAsFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class BluetoothSessionTest {
    private class CountingDriver : ScanArbiter.Driver {
        var leStarts = 0
        var leStops = 0

        override fun startLeScan(onResult: (DeviceFound) -> Unit): Boolean {
            leStarts++
            return true
        }

        override fun stopLeScan() {
            leStops++
        }

        override fun startClassicDiscovery(): Boolean = true

        override fun cancelClassicDiscovery() = Unit
    }

    @Test
    fun sessionPublishesInitialAdapterAndReleasesLeasesOnDisconnect() = runTest {
        val driver = CountingDriver()
        val closedSessions = mutableListOf<String>()
        var serviceRef: BluetoothGrpcService? = null
        val arbiter = ScanArbiter(
            driver = driver,
            onBroadcastEvent = { serviceRef?.broadcastEvent(it) },
            onSessionEvent = { sid, ev -> serviceRef?.sendToSession(sid, ev) },
        )
        val snapshot = AdapterInfo.newBuilder()
            .setAddress("02:41:53:4C:00:01")
            .setName("Test Virtual BT")
            .setAvailable(true)
            .setPowered(true)
            .setPermissionGranted(true)
            .setLeSupported(true)
            .build()
        val service = BluetoothGrpcService(
            adapterSnapshot = { snapshot },
            createBondFn = { true },
            fetchUuidsFn = { UuidList.getDefaultInstance() },
            scanArbiter = arbiter,
            gattClient = null,
            bleAdvertising = null,
            gattPeripheral = null,
            streamBridge = null,
            onSessionClosed = { closedSessions.add(it) },
        )
        serviceRef = service

        val input = Channel<ClientSignal>(Channel.UNLIMITED)
        val initialEvent = CompletableDeferred<HostEvent>()
        val collector = launch {
            service.session(input.consumeAsFlow()).collect { ev ->
                if (!initialEvent.isCompleted) {
                    assertTrue(initialEvent.complete(ev))
                }
            }
        }

        input.send(
            ClientSignal.newBuilder()
                .setHello(SessionHello.newBuilder().setSessionId("container-1").build())
                .build(),
        )
        val first = initialEvent.await()
        assertTrue(first.hasAdapterChanged())
        assertEquals("02:41:53:4C:00:01", first.adapterChanged.address)

        val discoveryReply = service.setDiscovery(
            DiscoveryRequest.newBuilder()
                .setSessionId("container-1")
                .setEnabled(true)
                .setTransportMask(ScanArbiter.MASK_LE_ALL)
                .build(),
        )
        assertEquals(Empty.getDefaultInstance(), discoveryReply)
        assertEquals(1, driver.leStarts)
        assertEquals(1, arbiter.activeLeaseCount())

        // Closing the container's gRPC session stream must release its scan lease automatically.
        assertTrue(input.close())
        collector.join()

        assertEquals(1, driver.leStops)
        assertEquals(0, arbiter.activeLeaseCount())
        assertEquals(0, service.activeSessionCount())
        assertTrue(closedSessions.contains("container-1"))
    }
}
