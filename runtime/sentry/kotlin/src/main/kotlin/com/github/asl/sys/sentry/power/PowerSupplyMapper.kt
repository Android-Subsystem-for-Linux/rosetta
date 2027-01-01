package com.github.asl.sys.sentry.power

import com.github.asl.sys.sentry.gobind.proxy.PeripheralBattery
import com.github.asl.sys.sentry.gobind.proxy.PowerSupplySnapshot
import kotlin.math.roundToInt

internal enum class RawBatteryStatus {
    UNKNOWN,
    CHARGING,
    DISCHARGING,
    NOT_CHARGING,
    FULL,
}

internal enum class RawBatteryHealth {
    UNKNOWN,
    GOOD,
    OVERHEAT,
    DEAD,
    OVER_VOLTAGE,
    UNSPECIFIED_FAILURE,
    COLD,
}

internal data class RawSystemBattery(
    val present: Boolean,
    val pluggedMask: Int,
    val status: RawBatteryStatus = RawBatteryStatus.UNKNOWN,
    val level: Int = -1,
    val scale: Int = -1,
    val propertyCapacity: Int = Int.MIN_VALUE,
    val health: RawBatteryHealth = RawBatteryHealth.UNKNOWN,
    val technology: String? = null,
    val voltageMv: Int = -1,
    val currentNowUa: Int = Int.MIN_VALUE,
    val currentAvgUa: Int = Int.MIN_VALUE,
    val chargeCounterUah: Int = Int.MIN_VALUE,
    val energyCounterNwh: Long = Long.MIN_VALUE,
    val temperatureDeciC: Int = Int.MIN_VALUE,
    val cycleCount: Int = -1,
    val chargeTimeRemainingMs: Long = -1L,
)

internal data class RawPeripheralCapabilities(
    val gamepad: Boolean = false,
    val stylus: Boolean = false,
    val mouse: Boolean = false,
    val touchpad: Boolean = false,
    val alphabeticKeyboard: Boolean = false,
)

internal data class RawPeripheralBattery(
    val deviceId: Int,
    val name: String?,
    val vendorId: Int = 0,
    val productId: Int = 0,
    val capabilities: RawPeripheralCapabilities = RawPeripheralCapabilities(),
    val status: RawBatteryStatus = RawBatteryStatus.UNKNOWN,
    val capacityFraction: Float = Float.NaN,
)

/**
 * Pure translation from raw Android battery and peripheral inputs into gobind
 * [PowerSupplySnapshot] records aligned with Linux `sysfs-class-power` ABI.
 */
internal object PowerSupplyMapper {
    const val STATUS_CHARGING = "Charging"
    const val STATUS_DISCHARGING = "Discharging"
    const val STATUS_NOT_CHARGING = "Not charging"
    const val STATUS_FULL = "Full"
    const val STATUS_UNKNOWN = "Unknown"

    private const val TEMP_MIN_DECI_C = -1000
    private const val TEMP_MAX_DECI_C = 2000
    private const val MAX_HARDWARE_ID = 0xffff

    fun toSnapshot(
        system: RawSystemBattery?,
        peripherals: List<RawPeripheralBattery>,
    ): PowerSupplySnapshot {
        val mappedPeripherals = peripherals
            .filter { it.deviceId > 0 }
            .map(::mapPeripheral)
            .sortedBy { it.deviceID }
        if (system == null) {
            return emptySystemSnapshot(
                hasSystemSupply = false,
                acOnline = false,
                peripherals = mappedPeripherals,
            )
        }
        val acOnline = system.pluggedMask != 0
        if (!system.present) {
            return emptySystemSnapshot(
                hasSystemSupply = true,
                acOnline = acOnline,
                peripherals = mappedPeripherals,
            )
        }
        return mapPresentBattery(system, acOnline, mappedPeripherals)
    }

    private fun emptySystemSnapshot(
        hasSystemSupply: Boolean,
        acOnline: Boolean,
        peripherals: List<PeripheralBattery>,
    ): PowerSupplySnapshot = PowerSupplySnapshot(
        hasSystemSupply = hasSystemSupply,
        hasBattery = false,
        acOnline = acOnline,
        status = "",
        hasCapacity = false,
        capacity = 0L,
        health = "",
        technology = "",
        hasVoltage = false,
        voltageUv = 0L,
        hasCurrentNow = false,
        currentNowUa = 0L,
        hasCurrentAvg = false,
        currentAvgUa = 0L,
        hasChargeNow = false,
        chargeNowUah = 0L,
        hasEnergyNow = false,
        energyNowUwh = 0L,
        hasTemp = false,
        tempDeciC = 0L,
        hasCycleCount = false,
        cycleCount = 0L,
        hasTimeToFull = false,
        timeToFullSec = 0L,
        peripherals = peripherals,
    )

    private fun mapPresentBattery(
        system: RawSystemBattery,
        acOnline: Boolean,
        peripherals: List<PeripheralBattery>,
    ): PowerSupplySnapshot {
        val capacity = mapSystemCapacity(system.level, system.scale, system.propertyCapacity)
        val hasVoltage = system.voltageMv > 0
        val hasCurrentNow = system.currentNowUa != Int.MIN_VALUE
        val hasCurrentAvg = system.currentAvgUa != Int.MIN_VALUE
        val hasChargeNow = system.chargeCounterUah > 0
        val energyUwh = if (system.energyCounterNwh > 0L) system.energyCounterNwh / 1000L else 0L
        val hasEnergyNow = energyUwh > 0L
        val hasTemp = system.temperatureDeciC in TEMP_MIN_DECI_C..TEMP_MAX_DECI_C
        val hasCycleCount = system.cycleCount >= 0
        val timeToFullSec = computeTimeToFullSec(system.status, system.chargeTimeRemainingMs)
        return PowerSupplySnapshot(
            hasSystemSupply = true,
            hasBattery = true,
            acOnline = acOnline,
            status = mapStatus(system.status),
            hasCapacity = capacity != null,
            capacity = capacity ?: 0L,
            health = mapHealth(system.health),
            technology = normalizeTechnology(system.technology),
            hasVoltage = hasVoltage,
            voltageUv = if (hasVoltage) system.voltageMv.toLong() * 1000L else 0L,
            hasCurrentNow = hasCurrentNow,
            currentNowUa = if (hasCurrentNow) system.currentNowUa.toLong() else 0L,
            hasCurrentAvg = hasCurrentAvg,
            currentAvgUa = if (hasCurrentAvg) system.currentAvgUa.toLong() else 0L,
            hasChargeNow = hasChargeNow,
            chargeNowUah = if (hasChargeNow) system.chargeCounterUah.toLong() else 0L,
            hasEnergyNow = hasEnergyNow,
            energyNowUwh = if (hasEnergyNow) energyUwh else 0L,
            hasTemp = hasTemp,
            tempDeciC = if (hasTemp) system.temperatureDeciC.toLong() else 0L,
            hasCycleCount = hasCycleCount,
            cycleCount = if (hasCycleCount) system.cycleCount.toLong() else 0L,
            hasTimeToFull = timeToFullSec != null,
            timeToFullSec = timeToFullSec ?: 0L,
            peripherals = peripherals,
        )
    }

    private fun mapPeripheral(raw: RawPeripheralBattery): PeripheralBattery {
        val capacity = mapPeripheralCapacity(raw.capacityFraction)
        return PeripheralBattery(
            deviceID = raw.deviceId.toLong(),
            name = sanitizeName(raw.name),
            vendorID = raw.vendorId.takeIf { it in 1..MAX_HARDWARE_ID }?.toLong() ?: 0L,
            productID = raw.productId.takeIf { it in 1..MAX_HARDWARE_ID }?.toLong() ?: 0L,
            kind = classifyPeripheralKind(raw.capabilities),
            status = mapStatus(raw.status),
            hasCapacity = capacity != null,
            capacity = capacity ?: 0L,
        )
    }

    private fun mapSystemCapacity(level: Int, scale: Int, propertyCapacity: Int): Long? {
        if (level >= 0 && scale > 0) {
            val scaleLong = scale.toLong()
            val pct = (level.toLong() * 100L + scaleLong / 2L) / scaleLong
            return pct.coerceIn(0L, 100L)
        }
        return propertyCapacity.takeIf { it in 0..100 }?.toLong()
    }

    private fun mapPeripheralCapacity(fraction: Float): Long? {
        if (!fraction.isFinite() || fraction < 0.0f) return null
        return (fraction.coerceIn(0.0f, 1.0f) * 100.0f).roundToInt().toLong()
    }

    private fun computeTimeToFullSec(status: RawBatteryStatus, remainingMs: Long): Long? {
        if (status != RawBatteryStatus.CHARGING || remainingMs <= 0L) return null
        val rounded = (remainingMs / 1000L) + if (remainingMs % 1000L >= 500L) 1L else 0L
        return rounded.takeIf { it > 0L }
    }

    internal fun mapStatus(status: RawBatteryStatus): String = when (status) {
        RawBatteryStatus.CHARGING -> STATUS_CHARGING
        RawBatteryStatus.DISCHARGING -> STATUS_DISCHARGING
        RawBatteryStatus.NOT_CHARGING -> STATUS_NOT_CHARGING
        RawBatteryStatus.FULL -> STATUS_FULL
        RawBatteryStatus.UNKNOWN -> STATUS_UNKNOWN
    }

    internal fun mapHealth(health: RawBatteryHealth): String = when (health) {
        RawBatteryHealth.GOOD -> "Good"
        RawBatteryHealth.OVERHEAT -> "Overheat"
        RawBatteryHealth.DEAD -> "Dead"
        RawBatteryHealth.OVER_VOLTAGE -> "Over voltage"
        RawBatteryHealth.UNSPECIFIED_FAILURE -> "Unspecified failure"
        RawBatteryHealth.COLD -> "Cold"
        RawBatteryHealth.UNKNOWN -> "Unknown"
    }

    internal fun normalizeTechnology(raw: String?): String {
        if (raw.isNullOrBlank()) return "Unknown"
        val key = buildString(raw.length) {
            for (ch in raw) {
                if (ch != '-' && ch != '_' && !ch.isWhitespace()) {
                    append(ch.lowercaseChar())
                }
            }
        }
        return when (key) {
            "liion", "lithiumion" -> "Li-ion"
            "lipoly", "lipo", "lipolymer", "lithiumpolymer" -> "Li-poly"
            "life", "lifepo4" -> "LiFe"
            "nimh" -> "NiMH"
            "nicd" -> "NiCd"
            "limn" -> "LiMn"
            else -> "Unknown"
        }
    }

    internal fun classifyPeripheralKind(capabilities: RawPeripheralCapabilities): String = when {
        capabilities.gamepad -> "gamepad"
        capabilities.stylus -> "stylus"
        capabilities.mouse -> "mouse"
        capabilities.touchpad -> "touchpad"
        capabilities.alphabeticKeyboard -> "keyboard"
        else -> ""
    }

    internal fun sanitizeName(raw: String?): String {
        if (raw.isNullOrEmpty()) return ""
        val out = StringBuilder(raw.length)
        var lastWasSpace = false
        for (ch in raw) {
            when {
                ch == '\t' || ch == '\n' || ch == '\r' || ch == ' ' -> {
                    if (out.isNotEmpty() && !lastWasSpace) {
                        out.append(' ')
                        lastWasSpace = true
                    }
                }

                ch.code < 0x20 || ch.code == 0x7f -> Unit

                else -> {
                    out.append(ch)
                    lastWasSpace = false
                }
            }
        }
        if (lastWasSpace && out.isNotEmpty()) {
            out.setLength(out.length - 1)
        }
        return out.toString()
    }
}
