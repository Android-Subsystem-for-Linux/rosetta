package com.github.asl.sys.bluetooth

import com.github.asl.sys.bluetooth.bindings.BluetoothException
import com.github.asl.sys.bluetooth.bindings.NativeDeviceFound
import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattService
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class BluetoothSessionTest {
    private class CountingDriver : ScanArbiter.Driver {
        var leStarts = 0
        var leStops = 0

        override fun startLeScan(
            onResult: (NativeDeviceFound) -> Unit,
            onFailed: (errorCode: Int) -> Unit,
        ): Boolean {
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
    fun hostBridgeDelegatesOperationsAndReleasesSessionLeases() = runTest {
        val driver = CountingDriver()
        val discoveryEvents = mutableListOf<Triple<String, Boolean, Int>>()
        val closedSessions = mutableListOf<String>()
        val arbiter = ScanArbiter(
            driver = driver,
            onDeviceFound = { _, _ -> },
            onDiscoveryChanged = { sid, active, mask ->
                discoveryEvents.add(Triple(sid, active, mask))
            },
        )
        val gattPeripheral = GattPeripheralManager(
            backend = object : GattPeripheralManager.Backend {
                override fun openServer(
                    callbacks: GattPeripheralManager.ServerCallbacks,
                ): GattPeripheralManager.ServerHandle =
                    object : GattPeripheralManager.ServerHandle {
                        override fun syncServices(database: NativeGattDatabase): Boolean = true

                        override fun sendResponse(
                            remoteAddress: String,
                            requestId: Int,
                            status: Int,
                            offset: Int,
                            value: ByteArray?,
                        ) = Unit

                        override fun notifyCharacteristic(
                            remoteAddress: String?,
                            valueHandle: Int,
                            indication: Boolean,
                            value: ByteArray,
                        ) = Unit

                        override fun close() = Unit
                    }
            },
            onCentralConnection = { _, _, _, _ -> },
            onServerRequest = { _, _ -> },
        )

        val host = BluetoothService.HostBridge(
            scope = this,
            createBondFn = { true },
            fetchUuidsFn = { listOf("00001101-0000-1000-8000-00805f9b34fb") },
            scanArbiter = arbiter,
            gattPeripheral = gattPeripheral,
            onSessionClosedFn = { closedSessions.add(it) },
        )

        host.setDiscovery("container-1", true, ScanArbiter.MASK_LE_ALL.toUInt())
        assertEquals(1, driver.leStarts)
        assertEquals(1, arbiter.activeLeaseCount())
        assertEquals(
            listOf(Triple("container-1", true, ScanArbiter.MASK_LE_ALL)),
            discoveryEvents,
        )

        val uuids = host.fetchUuids(
            sessionId = "container-1",
            address = "AA:BB:CC:DD:EE:FF",
            addressType = AdapterMonitor.ADDR_TYPE_BREDR,
        )
        assertEquals(listOf("00001101-0000-1000-8000-00805f9b34fb"), uuids)

        val db = NativeGattDatabase(
            listOf(
                NativeGattService(
                    startHandle = 1u,
                    endHandle = 4u,
                    uuid = "0000180d-0000-1000-8000-00805f9b34fb",
                    primary = true,
                    characteristics = emptyList(),
                ),
            ),
        )
        host.syncGattServer("container-1", db)

        try {
            host.syncGattServer("container-2", db)
            fail("Expected second container sync to fail with BluetoothException.Failed")
        } catch (err: BluetoothException.Failed) {
            assertTrue(err.reason.contains("container-1"))
        }

        host.releaseSession("container-1")
        assertEquals(listOf("container-1"), closedSessions)
        assertEquals(1, driver.leStops)
        assertEquals(0, arbiter.activeLeaseCount())
    }
}
