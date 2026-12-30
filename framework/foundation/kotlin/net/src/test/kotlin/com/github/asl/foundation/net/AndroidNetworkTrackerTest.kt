package com.github.asl.foundation.net

import kotlin.time.Duration.Companion.milliseconds
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.runBlocking
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test

class AndroidNetworkTrackerTest {
    private class FakeRegistrar : AndroidNetworkTracker.NetworkRegistrar {
        var registerCount: Int = 0
        var unregisterCount: Int = 0
        val activeSinks =
            LinkedHashMap<NetworkBindSpec, AndroidNetworkTracker.NetworkObservationSink>()

        override fun register(
            spec: NetworkBindSpec,
            sink: AndroidNetworkTracker.NetworkObservationSink,
        ): AndroidNetworkTracker.NetworkRegistration {
            registerCount++
            activeSinks[spec] = sink
            return AndroidNetworkTracker.NetworkRegistration {
                unregisterCount++
                if (activeSinks[spec] === sink) {
                    activeSinks.remove(spec)
                }
            }
        }
    }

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
    fun refcountsRegistrationsAcrossSharedLeases() {
        val registrar = FakeRegistrar()
        val tracker = AndroidNetworkTracker(registrar)
        val spec = NetworkBindSpec.Transport.CELLULAR

        val leaseA = tracker.acquire(spec)
        val leaseB = tracker.acquire(spec)
        assertEquals(1, registrar.registerCount)
        assertEquals(0, registrar.unregisterCount)

        // Idempotent close on leaseA keeps registration alive for leaseB.
        leaseA.close()
        leaseA.close()
        assertEquals(0, registrar.unregisterCount)

        leaseB.close()
        assertEquals(1, registrar.unregisterCount)

        // Subsequent acquire creates a fresh registration.
        val leaseC = tracker.acquire(spec)
        assertEquals(2, registrar.registerCount)
        leaseC.close()
        assertEquals(2, registrar.unregisterCount)
    }

    @Test
    fun prefersValidatedNetworkAndFallsBackOnLoss() {
        val registrar = FakeRegistrar()
        val tracker = AndroidNetworkTracker(registrar)
        val spec = NetworkBindSpec.Transport.WIFI

        tracker.acquire(spec).use { lease ->
            val sink = registrar.activeSinks.getValue(spec)
            assertEquals(BoundNetworkState.Unavailable, lease.state.value)

            sink.onUpdate(AndroidNetworkTracker.ObservedNetwork(handle = 101L, validated = false))
            assertEquals(BoundNetworkState.Available(101L), lease.state.value)

            sink.onUpdate(AndroidNetworkTracker.ObservedNetwork(handle = 202L, validated = true))
            assertEquals(BoundNetworkState.Available(202L), lease.state.value)

            sink.onLost(202L)
            assertEquals(BoundNetworkState.Available(101L), lease.state.value)

            sink.onLost(101L)
            assertEquals(BoundNetworkState.Unavailable, lease.state.value)
        }
    }

    @Test
    fun requestNetworkReplacementDropsSupersededValidatedNetworkAndFailsClosedOnLoss() {
        val registrar = FakeRegistrar()
        val tracker = AndroidNetworkTracker(registrar)
        val spec = NetworkBindSpec.Transport.CELLULAR

        tracker.acquire(spec).use { lease ->
            val sink = registrar.activeSinks.getValue(spec)
            sink.onUpdate(
                AndroidNetworkTracker.ObservedNetwork(handle = 101L, validated = true),
                replaceExisting = true,
            )
            assertEquals(BoundNetworkState.Available(101L), lease.state.value)

            // requestNetwork hands over to N2 without sending onLost(N1): must switch immediately
            // even while N2 is not yet validated, and go Unavailable when N2 is lost.
            sink.onUpdate(
                AndroidNetworkTracker.ObservedNetwork(handle = 202L, validated = false),
                replaceExisting = true,
            )
            assertEquals(BoundNetworkState.Available(202L), lease.state.value)

            sink.onLost(202L)
            assertEquals(BoundNetworkState.Unavailable, lease.state.value)
        }
    }

    @Test
    fun matchesPrimaryAndRouteInterfacesAndDropsWhenRenamed() {
        val registrar = FakeRegistrar()
        val tracker = AndroidNetworkTracker(registrar)
        val spec = NetworkBindSpec.Interface("v4-rmnet_data0")

        tracker.acquire(spec).use { lease ->
            val sink = registrar.activeSinks.getValue(spec)
            sink.onUpdate(
                AndroidNetworkTracker.ObservedNetwork(
                    handle = 10L,
                    validated = true,
                    interfaceNames = setOf("wlan0"),
                ),
            )
            assertEquals(BoundNetworkState.Unavailable, lease.state.value)

            sink.onUpdate(
                AndroidNetworkTracker.ObservedNetwork(
                    handle = 20L,
                    validated = true,
                    interfaceNames = setOf("rmnet_data0", "v4-rmnet_data0"),
                ),
            )
            assertEquals(BoundNetworkState.Available(20L), lease.state.value)

            // LinkProperties update removes the stacked interface -> fail-closed.
            sink.onUpdate(
                AndroidNetworkTracker.ObservedNetwork(
                    handle = 20L,
                    validated = true,
                    interfaceNames = setOf("rmnet_data0"),
                ),
            )
            assertEquals(BoundNetworkState.Unavailable, lease.state.value)
        }
    }

    @Test
    fun awaitInitialResolvesOnArrivalOrTimesOutFailClosedWhileKeepingListener() = runBlocking {
        val registrar = FakeRegistrar()
        val tracker = AndroidNetworkTracker(registrar)
        val spec = NetworkBindSpec.Transport.VPN

        tracker.acquire(spec).use { lease ->
            assertEquals(BoundNetworkState.Unavailable, lease.awaitInitial(50.milliseconds))
            assertEquals(0, registrar.unregisterCount)

            val waiting = async { lease.awaitInitial(500.milliseconds) }
            delay(30.milliseconds)
            registrar.activeSinks.getValue(spec).onUpdate(
                AndroidNetworkTracker.ObservedNetwork(handle = 777L, validated = true),
            )
            assertEquals(BoundNetworkState.Available(777L), waiting.await())
        }
    }
}
