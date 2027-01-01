package com.github.asl.sys.sentry.power

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PowerSupplyMapperTest {
    @Test
    fun nullSystemProducesNoSystemSupplyWhileRetainingSortedPeripherals() {
        val snap = PowerSupplyMapper.toSnapshot(
            system = null,
            peripherals = listOf(
                RawPeripheralBattery(
                    deviceId = 12,
                    name = "Second Pad",
                    capabilities = RawPeripheralCapabilities(gamepad = true),
                    status = RawBatteryStatus.DISCHARGING,
                    capacityFraction = 0.5f,
                ),
                RawPeripheralBattery(deviceId = 0, name = "Invalid Zero"),
                RawPeripheralBattery(deviceId = -3, name = "Invalid Negative"),
                RawPeripheralBattery(
                    deviceId = 4,
                    name = "First Stylus",
                    capabilities = RawPeripheralCapabilities(stylus = true),
                    status = RawBatteryStatus.FULL,
                    capacityFraction = 1.0f,
                ),
            ),
        )
        assertFalse(snap.hasSystemSupply)
        assertFalse(snap.hasBattery)
        assertFalse(snap.acOnline)
        assertEquals(listOf(4L, 12L), snap.peripherals.map { it.deviceID })
        assertEquals("stylus", snap.peripherals[0].kind)
        assertEquals("gamepad", snap.peripherals[1].kind)
    }

    @Test
    fun absentBatteryExposesAcOnlineWithoutBatteryFields() {
        val snap = PowerSupplyMapper.toSnapshot(
            system = RawSystemBattery(
                present = false,
                pluggedMask = 4,
                status = RawBatteryStatus.CHARGING,
                level = 50,
                scale = 100,
                voltageMv = 4200,
                temperatureDeciC = 300,
            ),
            peripherals = emptyList(),
        )
        assertTrue(snap.hasSystemSupply)
        assertFalse(snap.hasBattery)
        assertTrue(snap.acOnline)
        assertEquals("", snap.status)
        assertFalse(snap.hasCapacity)
        assertFalse(snap.hasVoltage)
        assertFalse(snap.hasTemp)
    }

    @Test
    fun capacityUsesLevelScaleRoundingAndFallsBackToPropertyCapacity() {
        val third = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 0, level = 1, scale = 3),
            emptyList(),
        )
        assertTrue(third.hasCapacity)
        assertEquals(33L, third.capacity)

        val twoThirds = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 0, level = 2, scale = 3),
            emptyList(),
        )
        assertEquals(67L, twoThirds.capacity)

        val clamped = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 1, level = 105, scale = 100),
            emptyList(),
        )
        assertEquals(100L, clamped.capacity)

        val fallback = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 0,
                level = -1,
                scale = 0,
                propertyCapacity = 42,
            ),
            emptyList(),
        )
        assertTrue(fallback.hasCapacity)
        assertEquals(42L, fallback.capacity)

        val missing = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 0,
                level = -1,
                scale = 100,
                propertyCapacity = Int.MIN_VALUE,
            ),
            emptyList(),
        )
        assertFalse(missing.hasCapacity)
        assertEquals(0L, missing.capacity)
    }

    @Test
    fun preservesNegativeAndZeroSignedTelemetryWhileFilteringSentinels() {
        val negativeAndZero = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 0,
                voltageMv = 3850,
                currentNowUa = -450_000,
                currentAvgUa = 0,
                chargeCounterUah = 4_200_000,
                energyCounterNwh = 19_250_000_000L,
                temperatureDeciC = -50,
                cycleCount = 0,
            ),
            emptyList(),
        )
        assertTrue(negativeAndZero.hasVoltage)
        assertEquals(3_850_000L, negativeAndZero.voltageUv)
        assertTrue(negativeAndZero.hasCurrentNow)
        assertEquals(-450_000L, negativeAndZero.currentNowUa)
        assertTrue(negativeAndZero.hasCurrentAvg)
        assertEquals(0L, negativeAndZero.currentAvgUa)
        assertTrue(negativeAndZero.hasChargeNow)
        assertEquals(4_200_000L, negativeAndZero.chargeNowUah)
        assertTrue(negativeAndZero.hasEnergyNow)
        assertEquals(19_250_000L, negativeAndZero.energyNowUwh)
        assertTrue(negativeAndZero.hasTemp)
        assertEquals(-50L, negativeAndZero.tempDeciC)
        assertTrue(negativeAndZero.hasCycleCount)
        assertEquals(0L, negativeAndZero.cycleCount)

        val zeroTempAndCurrent = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 1,
                currentNowUa = 0,
                currentAvgUa = -120_000,
                temperatureDeciC = 0,
            ),
            emptyList(),
        )
        assertTrue(zeroTempAndCurrent.hasCurrentNow)
        assertEquals(0L, zeroTempAndCurrent.currentNowUa)
        assertTrue(zeroTempAndCurrent.hasCurrentAvg)
        assertEquals(-120_000L, zeroTempAndCurrent.currentAvgUa)
        assertTrue(zeroTempAndCurrent.hasTemp)
        assertEquals(0L, zeroTempAndCurrent.tempDeciC)

        val tempBounds = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 0, temperatureDeciC = -1000),
            emptyList(),
        )
        assertTrue(tempBounds.hasTemp)
        assertEquals(-1000L, tempBounds.tempDeciC)

        val tempUpperBound = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 0, temperatureDeciC = 2000),
            emptyList(),
        )
        assertTrue(tempUpperBound.hasTemp)
        assertEquals(2000L, tempUpperBound.tempDeciC)

        val sentinels = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 0,
                voltageMv = 0,
                currentNowUa = Int.MIN_VALUE,
                currentAvgUa = Int.MIN_VALUE,
                chargeCounterUah = 0,
                energyCounterNwh = 999L,
                temperatureDeciC = Int.MIN_VALUE,
                cycleCount = -1,
            ),
            emptyList(),
        )
        assertFalse(sentinels.hasVoltage)
        assertFalse(sentinels.hasCurrentNow)
        assertFalse(sentinels.hasCurrentAvg)
        assertFalse(sentinels.hasChargeNow)
        assertFalse(sentinels.hasEnergyNow)
        assertFalse(sentinels.hasTemp)
        assertFalse(sentinels.hasCycleCount)

        val tempTooLow = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 0, temperatureDeciC = -1001),
            emptyList(),
        )
        assertFalse(tempTooLow.hasTemp)

        val tempTooHigh = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(present = true, pluggedMask = 0, temperatureDeciC = 2001),
            emptyList(),
        )
        assertFalse(tempTooHigh.hasTemp)
    }

    @Test
    fun timeToFullExposedOnlyWhenChargingAndRoundedSecondsPositive() {
        val subHalfSecond = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 1,
                status = RawBatteryStatus.CHARGING,
                chargeTimeRemainingMs = 499L,
            ),
            emptyList(),
        )
        assertFalse(subHalfSecond.hasTimeToFull)

        val roundsToOne = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 1,
                status = RawBatteryStatus.CHARGING,
                chargeTimeRemainingMs = 500L,
            ),
            emptyList(),
        )
        assertTrue(roundsToOne.hasTimeToFull)
        assertEquals(1L, roundsToOne.timeToFullSec)

        val roundsToTwo = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 1,
                status = RawBatteryStatus.CHARGING,
                chargeTimeRemainingMs = 1500L,
            ),
            emptyList(),
        )
        assertEquals(2L, roundsToTwo.timeToFullSec)

        val maxValueNoOverflow = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 1,
                status = RawBatteryStatus.CHARGING,
                chargeTimeRemainingMs = Long.MAX_VALUE,
            ),
            emptyList(),
        )
        assertTrue(maxValueNoOverflow.hasTimeToFull)
        assertTrue(maxValueNoOverflow.timeToFullSec > 0L)

        val discharging = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 0,
                status = RawBatteryStatus.DISCHARGING,
                chargeTimeRemainingMs = 60_000L,
            ),
            emptyList(),
        )
        assertFalse(discharging.hasTimeToFull)

        val full = PowerSupplyMapper.toSnapshot(
            RawSystemBattery(
                present = true,
                pluggedMask = 1,
                status = RawBatteryStatus.FULL,
                chargeTimeRemainingMs = 60_000L,
            ),
            emptyList(),
        )
        assertFalse(full.hasTimeToFull)
    }

    @Test
    fun mapsAllStatusesHealthsAndNormalizesTechnologies() {
        assertEquals("Charging", PowerSupplyMapper.mapStatus(RawBatteryStatus.CHARGING))
        assertEquals("Discharging", PowerSupplyMapper.mapStatus(RawBatteryStatus.DISCHARGING))
        assertEquals("Not charging", PowerSupplyMapper.mapStatus(RawBatteryStatus.NOT_CHARGING))
        assertEquals("Full", PowerSupplyMapper.mapStatus(RawBatteryStatus.FULL))
        assertEquals("Unknown", PowerSupplyMapper.mapStatus(RawBatteryStatus.UNKNOWN))

        assertEquals("Good", PowerSupplyMapper.mapHealth(RawBatteryHealth.GOOD))
        assertEquals("Overheat", PowerSupplyMapper.mapHealth(RawBatteryHealth.OVERHEAT))
        assertEquals("Dead", PowerSupplyMapper.mapHealth(RawBatteryHealth.DEAD))
        assertEquals("Over voltage", PowerSupplyMapper.mapHealth(RawBatteryHealth.OVER_VOLTAGE))
        assertEquals(
            "Unspecified failure",
            PowerSupplyMapper.mapHealth(RawBatteryHealth.UNSPECIFIED_FAILURE),
        )
        assertEquals("Cold", PowerSupplyMapper.mapHealth(RawBatteryHealth.COLD))
        assertEquals("Unknown", PowerSupplyMapper.mapHealth(RawBatteryHealth.UNKNOWN))

        assertEquals("Li-ion", PowerSupplyMapper.normalizeTechnology("Li-ion"))
        assertEquals("Li-ion", PowerSupplyMapper.normalizeTechnology("  LI_ION "))
        assertEquals("Li-ion", PowerSupplyMapper.normalizeTechnology("Lithium-ion"))
        assertEquals("Li-poly", PowerSupplyMapper.normalizeTechnology("Li-Po"))
        assertEquals("Li-poly", PowerSupplyMapper.normalizeTechnology("Li-polymer"))
        assertEquals("LiFe", PowerSupplyMapper.normalizeTechnology("LiFePO4"))
        assertEquals("NiMH", PowerSupplyMapper.normalizeTechnology("Ni-MH"))
        assertEquals("NiCd", PowerSupplyMapper.normalizeTechnology("ni_cd"))
        assertEquals("LiMn", PowerSupplyMapper.normalizeTechnology("Li-Mn"))
        assertEquals("Unknown", PowerSupplyMapper.normalizeTechnology(""))
        assertEquals("Unknown", PowerSupplyMapper.normalizeTechnology(null))
        assertEquals("Unknown", PowerSupplyMapper.normalizeTechnology("SolidState"))
    }

    @Test
    fun classifiesPeripheralsByPrioritySanitizesNamesAndMapsCapacities() {
        assertEquals(
            "gamepad",
            PowerSupplyMapper.classifyPeripheralKind(
                RawPeripheralCapabilities(
                    gamepad = true,
                    stylus = true,
                    mouse = true,
                    touchpad = true,
                    alphabeticKeyboard = true,
                ),
            ),
        )
        assertEquals(
            "stylus",
            PowerSupplyMapper.classifyPeripheralKind(
                RawPeripheralCapabilities(stylus = true, mouse = true, touchpad = true),
            ),
        )
        assertEquals(
            "mouse",
            PowerSupplyMapper.classifyPeripheralKind(
                RawPeripheralCapabilities(mouse = true, touchpad = true, alphabeticKeyboard = true),
            ),
        )
        assertEquals(
            "touchpad",
            PowerSupplyMapper.classifyPeripheralKind(
                RawPeripheralCapabilities(touchpad = true, alphabeticKeyboard = true),
            ),
        )
        assertEquals(
            "keyboard",
            PowerSupplyMapper.classifyPeripheralKind(
                RawPeripheralCapabilities(alphabeticKeyboard = true),
            ),
        )
        assertEquals("", PowerSupplyMapper.classifyPeripheralKind(RawPeripheralCapabilities()))

        assertEquals(
            "DualSense Wireless",
            PowerSupplyMapper.sanitizeName("  DualSense\t\r\nWireless\u0000\u007f  "),
        )
        assertEquals("", PowerSupplyMapper.sanitizeName("\n\t\u0007 "))

        val snap = PowerSupplyMapper.toSnapshot(
            system = null,
            peripherals = listOf(
                RawPeripheralBattery(
                    deviceId = 7,
                    name = "DualSense\nEvil=1",
                    vendorId = 0x054c,
                    productId = 0x0ce6,
                    capabilities = RawPeripheralCapabilities(gamepad = true),
                    status = RawBatteryStatus.CHARGING,
                    capacityFraction = 0.856f,
                ),
                RawPeripheralBattery(
                    deviceId = 9,
                    name = "Mouse",
                    vendorId = -1,
                    productId = 0x10000,
                    capabilities = RawPeripheralCapabilities(mouse = true),
                    status = RawBatteryStatus.UNKNOWN,
                    capacityFraction = Float.NaN,
                ),
                RawPeripheralBattery(
                    deviceId = 11,
                    name = "Pen",
                    capabilities = RawPeripheralCapabilities(stylus = true),
                    status = RawBatteryStatus.DISCHARGING,
                    capacityFraction = -0.2f,
                ),
            ),
        )
        assertEquals(3, snap.peripherals.size)

        val pad = snap.peripherals[0]
        assertEquals(7L, pad.deviceID)
        assertEquals("DualSense Evil=1", pad.name)
        assertEquals(0x054cL, pad.vendorID)
        assertEquals(0x0ce6L, pad.productID)
        assertEquals("gamepad", pad.kind)
        assertEquals("Charging", pad.status)
        assertTrue(pad.hasCapacity)
        assertEquals(86L, pad.capacity)

        val mouse = snap.peripherals[1]
        assertEquals(0L, mouse.vendorID)
        assertEquals(0L, mouse.productID)
        assertFalse(mouse.hasCapacity)

        val pen = snap.peripherals[2]
        assertFalse(pen.hasCapacity)
    }
}
