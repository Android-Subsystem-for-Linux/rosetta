package com.github.asl.sys.bluetooth

import com.github.asl.sys.bluetooth.bindings.NativeDeviceFound
import java.util.Locale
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
        var classicStartResult = true
        var leCallback: ((NativeDeviceFound) -> Unit)? = null
        var leFailCallback: ((Int) -> Unit)? = null

        override fun startLeScan(
            onResult: (NativeDeviceFound) -> Unit,
            onFailed: (errorCode: Int) -> Unit,
        ): Boolean {
            leStarts++
            leCallback = onResult
            leFailCallback = onFailed
            return true
        }

        override fun stopLeScan() {
            leStops++
            leCallback = null
            leFailCallback = null
        }

        override fun startClassicDiscovery(): Boolean {
            classicStarts++
            return classicStartResult
        }

        override fun cancelClassicDiscovery() {
            classicStops++
        }
    }

    private fun fakeDevice(
        address: String,
        addressType: UByte = AdapterMonitor.ADDR_TYPE_LE_PUBLIC,
    ): NativeDeviceFound = NativeDeviceFound(
        address = address,
        addressType = addressType,
        rssi = -55,
        flags = 0u,
        eirData = byteArrayOf(2, 1, 6),
        connectable = true,
    )

    @Test
    fun coalescesMultipleContainersWithPerSessionDeliveryAndCacheReplay() {
        var now = 1_000L
        val driver = FakeDriver()
        val found = mutableListOf<Pair<String, NativeDeviceFound>>()
        val changes = mutableListOf<Triple<String, Boolean, Int>>()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onDeviceFound = { sid, dev -> found.add(sid to dev) },
            onDiscoveryChanged = { sid, active, mask ->
                changes.add(Triple(sid, active, mask))
            },
        )

        assertTrue(
            arbiter.setDiscovery("c1", enabled = true, transportMask = ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, driver.leStarts)
        assertEquals(0, driver.leStops)

        val peer = fakeDevice("AA:BB:CC:DD:EE:01", AdapterMonitor.ADDR_TYPE_LE_PUBLIC)
        now += 500L
        driver.leCallback?.invoke(peer)
        // Must deliver with actual sessionId "c1", never empty string "".
        assertTrue(found.none { it.first.isEmpty() })
        assertEquals(
            listOf("c1" to "AA:BB:CC:DD:EE:01"),
            found.map { it.first to it.second.address },
        )

        // Second container joins while first is active: hardware scanner must not restart,
        // and cached device must be replayed immediately to c2.
        now += 1_000L
        assertTrue(
            arbiter.setDiscovery("c2", enabled = true, transportMask = ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, driver.leStarts)
        assertEquals(
            1,
            found.count { it.first == "c2" && it.second.address == "AA:BB:CC:DD:EE:01" },
        )

        // Classic-only container c3 must NOT receive LE devices (neither live nor replayed).
        assertTrue(
            arbiter.setDiscovery("c3", enabled = true, transportMask = ScanArbiter.MASK_BREDR),
        )
        assertEquals(0, found.count { it.first == "c3" })
        val classicPeer = fakeDevice("11:22:33:44:55:66", AdapterMonitor.ADDR_TYPE_BREDR)
        arbiter.onClassicDeviceFound(classicPeer)
        assertEquals(
            listOf("c3" to "11:22:33:44:55:66"),
            found.filter { it.second.address == "11:22:33:44:55:66" }
                .map { it.first to it.second.address },
        )

        // Releasing c1 keeps LE scanner running because c2 still holds an LE lease.
        arbiter.releaseSession("c1")
        assertEquals(0, driver.leStops)
        assertEquals(2, arbiter.activeLeaseCount())

        // Stopping c2 stops the underlying LE scanner; stopping c3 stops Classic.
        assertTrue(
            arbiter.setDiscovery("c2", enabled = false, transportMask = ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, driver.leStops)
        assertTrue(
            arbiter.setDiscovery("c3", enabled = false, transportMask = ScanArbiter.MASK_BREDR),
        )
        assertEquals(1, driver.classicStops)
        assertEquals(0, arbiter.activeLeaseCount())
        assertTrue(changes.none { it.first.isEmpty() })
    }

    @Test
    fun enforcesFiveStartsPerThirtySecondsWindowAndRecoversAfterExpiry() {
        var now = 10_000L
        val driver = FakeDriver()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onDeviceFound = { _, _ -> },
            onDiscoveryChanged = { _, _, _ -> },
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

    @Test
    fun recoversFromAsyncLeScanFailureAndClassicDiscoveryFinishedWithoutStalling() {
        var now = 1_000L
        val driver = FakeDriver()
        val changes = mutableListOf<Triple<String, Boolean, Int>>()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onDeviceFound = { _, _ -> },
            onDiscoveryChanged = { sid, active, mask ->
                changes.add(Triple(sid, active, mask))
            },
        )

        assertTrue(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
        assertEquals(1, driver.leStarts)
        val firstFailCb = driver.leFailCallback

        // Asynchronous onScanFailed clears active state and notifies affected session.
        firstFailCb?.invoke(2)
        assertEquals(0, arbiter.activeLeaseCount())
        assertTrue(changes.contains(Triple("c1", false, ScanArbiter.MASK_LE_ALL)))

        // Next start must actually restart hardware scanning instead of stalling.
        now += 1_000L
        assertTrue(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
        assertEquals(2, driver.leStarts)

        // Stale failure callback from previous generation must not kill the new active scan.
        firstFailCb?.invoke(2)
        assertEquals(1, arbiter.activeLeaseCount())

        // Classic discovery finish must clear classicActive so subsequent starts invoke driver.
        assertTrue(arbiter.setDiscovery("c2", true, ScanArbiter.MASK_BREDR))
        assertEquals(1, driver.classicStarts)
        arbiter.onClassicDiscoveryFinished()
        assertTrue(changes.contains(Triple("c2", false, ScanArbiter.MASK_BREDR)))
        assertTrue(arbiter.setDiscovery("c2", true, ScanArbiter.MASK_BREDR))
        assertEquals(2, driver.classicStarts)
    }

    @Test
    fun evictsLeastRecentlySeenDeviceRatherThanOldestInserted() {
        var now = 1_000L
        val driver = FakeDriver()
        val found = mutableListOf<Pair<String, NativeDeviceFound>>()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onDeviceFound = { sid, dev -> found.add(sid to dev) },
            onDiscoveryChanged = { _, _, _ -> },
        )

        assertTrue(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
        // Insert MAX_CACHED_DEVICES devices (0..127).
        for (i in 0 until ScanArbiter.MAX_CACHED_DEVICES) {
            now += 10L
            val addr = String.format(Locale.US, "AA:BB:CC:DD:%02X:%02X", i shr 8, i and 0xFF)
            driver.leCallback?.invoke(fakeDevice(addr))
        }
        // Refresh device #0 so it becomes the MOST recently seen (device #1 is now LRU).
        now += 10L
        driver.leCallback?.invoke(fakeDevice("AA:BB:CC:DD:00:00"))

        // Insert one more device (#128) to trigger LRU eviction.
        now += 10L
        driver.leCallback?.invoke(fakeDevice("AA:BB:CC:DD:00:80"))

        found.clear()
        assertTrue(arbiter.setDiscovery("c2", true, ScanArbiter.MASK_LE_ALL))
        val replayed = found.filter { it.first == "c2" }.map { it.second.address }.toSet()
        assertEquals(ScanArbiter.MAX_CACHED_DEVICES, replayed.size)
        assertTrue(
            "refreshed device #0 must NOT be evicted",
            replayed.contains("AA:BB:CC:DD:00:00"),
        )
        assertFalse(
            "stale device #1 must be evicted as LRU",
            replayed.contains("AA:BB:CC:DD:00:01"),
        )
    }

    @Test
    fun rollsBackExistingLeaseOnFailedUpgradeAndRejectsClassicOnlyFailure() {
        var now = 1_000L
        val driver = FakeDriver()
        val arbiter = ScanArbiter(
            driver = driver,
            clockMs = { now },
            onDeviceFound = { _, _ -> },
            onDiscoveryChanged = { _, _, _ -> },
        )

        // Classic-only failure must return false and leave no dangling lease.
        driver.classicStartResult = false
        assertFalse(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_BREDR))
        assertEquals(0, arbiter.activeLeaseCount())

        // Exhaust LE rate-limit window, then verify upgrading a Classic lease rolls back cleanly.
        driver.classicStartResult = true
        repeat(ScanArbiter.MAX_STARTS_PER_WINDOW) {
            now += 100L
            assertTrue(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_LE_ALL))
            assertTrue(arbiter.setDiscovery("c1", false, ScanArbiter.MASK_LE_ALL))
        }
        assertTrue(arbiter.setDiscovery("c1", true, ScanArbiter.MASK_BREDR))
        assertEquals(1, arbiter.activeLeaseCount())
        assertEquals(0, driver.classicStops)

        // Upgrading c1 to LE+Classic fails rate limit -> c1's Classic lease must remain intact.
        assertFalse(
            arbiter.setDiscovery("c1", true, ScanArbiter.MASK_BREDR or ScanArbiter.MASK_LE_ALL),
        )
        assertEquals(1, arbiter.activeLeaseCount())
        assertEquals(0, driver.classicStops)
    }
}
