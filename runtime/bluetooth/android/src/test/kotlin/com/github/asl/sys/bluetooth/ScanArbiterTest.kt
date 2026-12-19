package com.github.asl.sys.bluetooth

import com.github.asl.proto.bluetooth.AddressType
import com.github.asl.proto.bluetooth.DeviceFound
import com.github.asl.proto.bluetooth.HostEvent
import com.google.protobuf.ByteString
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class ScanArbiterTest {
    private class FakeDriver : ScanArbiter.Driver {
        var leStarts = 0
        var leStops = 0
        var classicStarts = 0
        var classicStops = 0
        var leCallback: ((DeviceFound) -> Unit)? = null

        override fun startLeScan(onResult: (DeviceFound) -> Unit): Boolean {
            leStarts++
            leCallback = onResult
            return true
        }

        override fun stopLeScan() {
            leStops++
            leCallback = null
        }

        override fun startClassicDiscovery(): Boolean {
            classicStarts++
            return true
        }

        override fun cancelClassicDiscovery() {
            classicStops++
        }
    }

    @Test
    fun coalescesMultipleContainersIntoSingleHardwareScanAndReplaysCache() {
        var now = 1_000L
        val driver = FakeDriver()
        val broadcasts = mutableListOf<HostEvent>()
        val perSession = mutableListOf<Pair<String, HostEvent>>()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onBroadcastEvent = { broadcasts.add(it) },
            onSessionEvent = { sid, ev -> perSession.add(sid to ev) },
        )

        assertTrue(
            arbiter.setDiscovery("c1", enabled = true, transportMask = ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, driver.leStarts)
        assertEquals(0, driver.leStops)

        val peer = DeviceFound.newBuilder()
            .setAddress("AA:BB:CC:DD:EE:01")
            .setAddressType(AddressType.ADDRESS_TYPE_LE_PUBLIC)
            .setRssi(-55)
            .setConnectable(true)
            .setEirData(ByteString.copyFrom(byteArrayOf(2, 1, 6)))
            .build()
        now += 500L
        driver.leCallback?.invoke(peer)
        assertTrue(
            broadcasts.any { it.hasDeviceFound() && it.deviceFound.address == "AA:BB:CC:DD:EE:01" },
        )

        // Second container joins while first is active: hardware scanner must not restart,
        // and cached device must be replayed immediately to c2.
        now += 1_000L
        assertTrue(
            arbiter.setDiscovery("c2", enabled = true, transportMask = ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, driver.leStarts)
        assertEquals(1, perSession.count { it.first == "c2" && it.second.hasDeviceFound() })

        // Releasing c1 keeps hardware scanner running because c2 still holds a lease.
        arbiter.releaseSession("c1")
        assertEquals(0, driver.leStops)
        assertEquals(1, arbiter.activeLeaseCount())

        // Stopping c2 finally stops the underlying scanner.
        assertTrue(
            arbiter.setDiscovery("c2", enabled = false, transportMask = ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, driver.leStops)
        assertEquals(0, arbiter.activeLeaseCount())
    }

    @Test
    fun enforcesFiveStartsPerThirtySecondsWindowAndRecoversAfterExpiry() {
        var now = 10_000L
        val driver = FakeDriver()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onBroadcastEvent = {},
            onSessionEvent = { _, _ -> },
        )

        repeat(ScanArbiter.MAX_STARTS_PER_WINDOW) { idx ->
            now += 1_000L
            assertTrue("start #$idx", arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
            assertTrue("stop #$idx", arbiter.setDiscovery("c1", false, ScanArbiter.MASK_LE_ALL))
        }
        assertEquals(ScanArbiter.MAX_STARTS_PER_WINDOW, driver.leStarts)

        // 6th start within 30s must be rejected without calling Android's scanner.
        now += 1_000L
        assertFalse(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
        assertEquals(ScanArbiter.MAX_STARTS_PER_WINDOW, driver.leStarts)
        assertEquals(0, arbiter.activeLeaseCount())

        // Advancing past the 30s window allows scanning again.
        now += ScanArbiter.RATE_LIMIT_WINDOW_MS
        assertTrue(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
        assertEquals(ScanArbiter.MAX_STARTS_PER_WINDOW + 1, driver.leStarts)
    }
}
