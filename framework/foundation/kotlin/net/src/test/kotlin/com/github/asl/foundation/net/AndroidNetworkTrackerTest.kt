package com.github.asl.foundation.net

import java.util.concurrent.atomic.AtomicInteger
import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class AndroidNetworkTrackerTest {
    @Test
    fun parseNetworkBindSpecValidatesTransportsAndInterfaces() {
        assertEquals(NetworkBindSpec.Transport.WIFI, NetworkBindSpec.parse("wifi"))
        assertEquals(NetworkBindSpec.Transport.CELLULAR, NetworkBindSpec.parse("cellular"))
        assertEquals(NetworkBindSpec.Transport.ETHERNET, NetworkBindSpec.parse("ethernet"))
        assertEquals(NetworkBindSpec.Transport.VPN, NetworkBindSpec.parse("vpn"))
        assertEquals(NetworkBindSpec.Transport.BLUETOOTH, NetworkBindSpec.parse("bluetooth"))
        assertEquals(NetworkBindSpec.Transport.USB, NetworkBindSpec.parse("usb"))
        assertEquals(NetworkBindSpec.Interface("wlan0"), NetworkBindSpec.parse("iface:wlan0"))
        assertEquals(
            NetworkBindSpec.Interface("v4-rmnet_data0"),
            NetworkBindSpec.parse("iface:v4-rmnet_data0"),
        )
        assertEquals("iface:tun0", NetworkBindSpec.Interface("tun0").annotationValue)

        for (bad in listOf(
            "",
            "WIFI",
            "default",
            "iface:",
            "iface:.",
            "iface:..",
            "iface:wlan 0",
            "iface:wlan/0",
            "iface:wlan:0",
            "iface:1234567890123456",
        )) {
            assertThrows(IllegalArgumentException::class.java) {
                NetworkBindSpec.parse(bad)
            }
        }
    }

    @Test
    fun prefersValidatedNetworkAndFallsBackOnLoss() {
        val tracker = NetworkCandidateTracker(NetworkBindSpec.Transport.WIFI)
        assertEquals(BoundNetworkState.Unavailable, tracker.state.value)

        tracker.onUpdate(ObservedNetwork(handle = 101L, validated = false))
        assertEquals(BoundNetworkState.Available(101L), tracker.state.value)

        tracker.onUpdate(ObservedNetwork(handle = 202L, validated = true))
        assertEquals(BoundNetworkState.Available(202L), tracker.state.value)

        tracker.onLost(202L)
        assertEquals(BoundNetworkState.Available(101L), tracker.state.value)

        tracker.onLost(101L)
        assertEquals(BoundNetworkState.Unavailable, tracker.state.value)
    }

    @Test
    fun requestNetworkReplacementDropsSupersededValidatedNetworkAndFailsClosedOnLoss() {
        val tracker = NetworkCandidateTracker(NetworkBindSpec.Transport.CELLULAR)
        tracker.onUpdate(ObservedNetwork(handle = 101L, validated = true), replaceExisting = true)
        assertEquals(BoundNetworkState.Available(101L), tracker.state.value)

        // requestNetwork hands over to N2 without sending onLost(N1): must switch immediately
        // even while N2 is not yet validated, and go Unavailable when N2 is lost.
        tracker.onUpdate(ObservedNetwork(handle = 202L, validated = false), replaceExisting = true)
        assertEquals(BoundNetworkState.Available(202L), tracker.state.value)

        tracker.onLost(202L)
        assertEquals(BoundNetworkState.Unavailable, tracker.state.value)
    }

    @Test
    fun matchesPrimaryAndRouteInterfacesAndDropsWhenRenamed() {
        val tracker = NetworkCandidateTracker(NetworkBindSpec.Interface("v4-rmnet_data0"))

        tracker.onUpdate(
            ObservedNetwork(handle = 10L, validated = true, interfaceNames = setOf("wlan0")),
        )
        assertEquals(BoundNetworkState.Unavailable, tracker.state.value)

        tracker.onUpdate(
            ObservedNetwork(
                handle = 20L,
                validated = true,
                interfaceNames = setOf("rmnet_data0", "v4-rmnet_data0"),
            ),
        )
        assertEquals(BoundNetworkState.Available(20L), tracker.state.value)

        // LinkProperties update removes the stacked interface -> fail-closed.
        tracker.onUpdate(
            ObservedNetwork(handle = 20L, validated = true, interfaceNames = setOf("rmnet_data0")),
        )
        assertEquals(BoundNetworkState.Unavailable, tracker.state.value)
    }

    @Test
    fun leaseAwaitInitialResolvesOnArrivalOrTimesOutAndClosesIdempotently() = runBlocking {
        val tracker = NetworkCandidateTracker(NetworkBindSpec.Transport.VPN)
        val releases = AtomicInteger(0)
        val lease = NetworkBindingLease(tracker.state) { releases.incrementAndGet() }

        assertEquals(BoundNetworkState.Unavailable, lease.awaitInitial(50.milliseconds))
        assertEquals(0, releases.get())

        val waiting = async { lease.awaitInitial(500.milliseconds) }
        delay(30.milliseconds)
        tracker.onUpdate(ObservedNetwork(handle = 777L, validated = true))
        assertEquals(BoundNetworkState.Available(777L), waiting.await())

        lease.close()
        lease.close()
        assertEquals(1, releases.get())
    }
}
