package com.github.asl.sys.sentry.power

import com.github.asl.sys.sentry.gobind.proxy.PowerSupplySnapshot

/**
 * Pure coalescing and throttling state machine for host [PowerSupplySnapshot] updates.
 *
 * Key state transitions (node presence, AC online, battery status/capacity/health/technology,
 * cycle count, or any peripheral change) publish immediately; pure telemetry jitter (voltage,
 * current, charge, energy, temperature, time-to-full) is coalesced within [telemetryCooldownMs]
 * with trailing flush.
 */
internal class PowerSupplyCoalescer(
    initial: PowerSupplySnapshot,
    initialPublishedAtMs: Long,
    private val telemetryCooldownMs: Long = DEFAULT_TELEMETRY_COOLDOWN_MS,
) {
    sealed interface Decision {
        data object Drop : Decision

        data class PublishNow(val snapshot: PowerSupplySnapshot) : Decision

        data class Defer(val delayMs: Long) : Decision
    }

    private var lastPublished: PowerSupplySnapshot = initial
    private var lastPublishedAtMs: Long = initialPublishedAtMs
    private var pending: PowerSupplySnapshot? = null

    fun offer(next: PowerSupplySnapshot, nowMs: Long): Decision {
        if (next == lastPublished) {
            pending = null
            return Decision.Drop
        }
        if (isKeyChange(lastPublished, next)) {
            pending = null
            return Decision.PublishNow(next)
        }
        val elapsed = (nowMs - lastPublishedAtMs).coerceAtLeast(0L)
        if (elapsed >= telemetryCooldownMs) {
            pending = null
            return Decision.PublishNow(next)
        }
        pending = next
        return Decision.Defer(telemetryCooldownMs - elapsed)
    }

    fun flushPending(nowMs: Long): Decision {
        val candidate = pending ?: return Decision.Drop
        if (candidate == lastPublished) {
            pending = null
            return Decision.Drop
        }
        val elapsed = (nowMs - lastPublishedAtMs).coerceAtLeast(0L)
        if (isKeyChange(lastPublished, candidate) || elapsed >= telemetryCooldownMs) {
            pending = null
            return Decision.PublishNow(candidate)
        }
        return Decision.Defer(telemetryCooldownMs - elapsed)
    }

    fun markPublished(snapshot: PowerSupplySnapshot, nowMs: Long) {
        lastPublished = snapshot
        lastPublishedAtMs = nowMs
        if (pending == snapshot) {
            pending = null
        }
    }

    companion object {
        const val DEFAULT_TELEMETRY_COOLDOWN_MS: Long = 5_000L

        internal fun isKeyChange(
            previous: PowerSupplySnapshot,
            current: PowerSupplySnapshot,
        ): Boolean = previous.hasSystemSupply != current.hasSystemSupply ||
            previous.hasBattery != current.hasBattery ||
            previous.acOnline != current.acOnline ||
            previous.status != current.status ||
            previous.hasCapacity != current.hasCapacity ||
            previous.capacity != current.capacity ||
            previous.health != current.health ||
            previous.technology != current.technology ||
            previous.hasCycleCount != current.hasCycleCount ||
            previous.cycleCount != current.cycleCount ||
            previous.peripherals != current.peripherals
    }
}
