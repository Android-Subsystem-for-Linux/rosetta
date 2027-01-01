package com.github.asl.sys.sentry.power

import com.github.asl.sys.sentry.gobind.proxy.PeripheralBattery
import com.github.asl.sys.sentry.gobind.proxy.PowerSupplySnapshot
import org.junit.Assert.assertEquals
import org.junit.Test

class PowerSupplyCoalescerTest {
    @Test
    fun identicalSnapshotIsDropped() {
        val base = baseSnapshot()
        val coalescer = PowerSupplyCoalescer(base, initialPublishedAtMs = 1_000L)

        assertEquals(PowerSupplyCoalescer.Decision.Drop, coalescer.offer(base, nowMs = 1_500L))
        assertEquals(PowerSupplyCoalescer.Decision.Drop, coalescer.flushPending(nowMs = 10_000L))
    }

    @Test
    fun keyStateChangesPublishImmediatelyEvenWithinCooldown() {
        val base = baseSnapshot()
        val coalescer = PowerSupplyCoalescer(base, initialPublishedAtMs = 1_000L)

        val acChanged = base.copy(acOnline = true)
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(acChanged),
            coalescer.offer(acChanged, nowMs = 1_100L),
        )
        coalescer.markPublished(acChanged, nowMs = 1_100L)

        val statusChanged = acChanged.copy(status = "Charging")
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(statusChanged),
            coalescer.offer(statusChanged, nowMs = 1_200L),
        )
        coalescer.markPublished(statusChanged, nowMs = 1_200L)

        val capacityChanged = statusChanged.copy(capacity = 81L)
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(capacityChanged),
            coalescer.offer(capacityChanged, nowMs = 1_300L),
        )
        coalescer.markPublished(capacityChanged, nowMs = 1_300L)

        val peripheralAdded = capacityChanged.copy(
            peripherals = listOf(
                PeripheralBattery(
                    deviceID = 7L,
                    name = "Gamepad",
                    vendorID = 0x054cL,
                    productID = 0x0ce6L,
                    kind = "gamepad",
                    status = "Discharging",
                    hasCapacity = true,
                    capacity = 75L,
                ),
            ),
        )
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(peripheralAdded),
            coalescer.offer(peripheralAdded, nowMs = 1_400L),
        )
    }

    @Test
    fun telemetryOnlyJitterIsDeferredAndCoalescedUntilCooldownExpires() {
        val base = baseSnapshot()
        val coalescer = PowerSupplyCoalescer(base, initialPublishedAtMs = 1_000L)

        val volt1 = base.copy(voltageUv = 4_010_000L)
        assertEquals(
            PowerSupplyCoalescer.Decision.Defer(4_000L),
            coalescer.offer(volt1, nowMs = 2_000L),
        )

        val volt2 = base.copy(voltageUv = 4_025_000L, currentNowUa = -510_000L, tempDeciC = 320L)
        assertEquals(
            PowerSupplyCoalescer.Decision.Defer(2_000L),
            coalescer.offer(volt2, nowMs = 4_000L),
        )

        assertEquals(
            PowerSupplyCoalescer.Decision.Defer(1_000L),
            coalescer.flushPending(nowMs = 5_000L),
        )
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(volt2),
            coalescer.flushPending(nowMs = 6_000L),
        )
        coalescer.markPublished(volt2, nowMs = 6_000L)
        assertEquals(PowerSupplyCoalescer.Decision.Drop, coalescer.flushPending(nowMs = 12_000L))
    }

    @Test
    fun revertingTelemetryBackToLastPublishedCancelsPendingFlush() {
        val base = baseSnapshot()
        val coalescer = PowerSupplyCoalescer(base, initialPublishedAtMs = 0L)

        val drifted = base.copy(voltageUv = 4_050_000L)
        assertEquals(
            PowerSupplyCoalescer.Decision.Defer(4_000L),
            coalescer.offer(drifted, nowMs = 1_000L),
        )
        assertEquals(PowerSupplyCoalescer.Decision.Drop, coalescer.offer(base, nowMs = 2_000L))
        assertEquals(PowerSupplyCoalescer.Decision.Drop, coalescer.flushPending(nowMs = 6_000L))
    }

    @Test
    fun telemetryChangeAfterCooldownPublishesImmediately() {
        val base = baseSnapshot()
        val coalescer = PowerSupplyCoalescer(base, initialPublishedAtMs = 1_000L)

        val updated = base.copy(tempDeciC = 350L)
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(updated),
            coalescer.offer(updated, nowMs = 6_000L),
        )
    }

    @Test
    fun keyChangeSupersedesPendingTelemetryAndResetsCooldown() {
        val base = baseSnapshot()
        val coalescer = PowerSupplyCoalescer(base, initialPublishedAtMs = 0L)

        val drifted = base.copy(voltageUv = 4_020_000L)
        assertEquals(
            PowerSupplyCoalescer.Decision.Defer(4_000L),
            coalescer.offer(drifted, nowMs = 1_000L),
        )

        val keyUpdate = drifted.copy(capacity = 79L)
        assertEquals(
            PowerSupplyCoalescer.Decision.PublishNow(keyUpdate),
            coalescer.offer(keyUpdate, nowMs = 2_000L),
        )
        coalescer.markPublished(keyUpdate, nowMs = 2_000L)

        assertEquals(PowerSupplyCoalescer.Decision.Drop, coalescer.flushPending(nowMs = 5_000L))

        val laterTelemetry = keyUpdate.copy(voltageUv = 4_030_000L)
        assertEquals(
            PowerSupplyCoalescer.Decision.Defer(3_000L),
            coalescer.offer(laterTelemetry, nowMs = 4_000L),
        )
    }

    private fun baseSnapshot(): PowerSupplySnapshot = PowerSupplySnapshot(
        hasSystemSupply = true,
        hasBattery = true,
        acOnline = false,
        status = "Discharging",
        hasCapacity = true,
        capacity = 80L,
        health = "Good",
        technology = "Li-ion",
        hasVoltage = true,
        voltageUv = 4_000_000L,
        hasCurrentNow = true,
        currentNowUa = -450_000L,
        hasCurrentAvg = true,
        currentAvgUa = -420_000L,
        hasChargeNow = true,
        chargeNowUah = 3_800_000L,
        hasEnergyNow = false,
        energyNowUwh = 0L,
        hasTemp = true,
        tempDeciC = 310L,
        hasCycleCount = true,
        cycleCount = 25L,
        hasTimeToFull = false,
        timeToFullSec = 0L,
        peripherals = emptyList(),
    )
}
