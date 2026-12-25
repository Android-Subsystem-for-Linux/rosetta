package com.github.asl.process

import android.os.IBinder
import android.os.RemoteException
import com.github.asl.binder.DeathHandle
import com.github.asl.binder.DeathHandle.Companion.linkDeathHandle
import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/**
 * Serializes [SupervisorService]'s dynamic foreground-service capability leases against the
 * manifest-declared [allowedMask] (Android `ServiceInfo.FOREGROUND_SERVICE_TYPE_*` bitmask),
 * handling concurrent starts, Binder death cleanup, and a short downgrade grace window.
 */
class SupervisorFgsController(
    private val scope: CoroutineScope,
    private val allowedMask: Int,
    private val applyForeground: (typeMask: Int) -> Boolean,
    private val graceDuration: Duration = DEFAULT_GRACE_DURATION,
) : AutoCloseable {
    private class Entry(var mask: Int, val deathHandle: DeathHandle)

    private val lock = Any()
    private val leases = HashMap<IBinder, Entry>()
    private var graceMask: Int = 0
    private var graceJob: Job? = null
    private var appliedMask: Int = 0
    private var startedForeground: Boolean = false
    private var closed: Boolean = false

    fun ensureForeground() {
        synchronized(lock) {
            if (closed) return
            val active = activeMaskLocked()
            val candidate = active or graceMask
            if (applyForeground(candidate)) {
                appliedMask = candidate
                startedForeground = true
                return
            }
            if (graceMask != 0) {
                cancelGraceLocked()
                if (applyForeground(active)) {
                    appliedMask = active
                    startedForeground = true
                    return
                }
            }
            if (active != 0 && applyForeground(0)) {
                appliedMask = 0
                startedForeground = true
            }
        }
    }

    fun acquire(token: IBinder, typeMask: Int): Boolean {
        require(typeMask != 0 && (typeMask and allowedMask.inv()) == 0) {
            "Undeclared FGS typeMask 0x${typeMask.toString(16)} " +
                "(allowed: 0x${allowedMask.toString(16)})"
        }
        synchronized(lock) {
            if (closed) return false
            val existing = leases[token]
            val previousMask = existing?.mask
            if (existing != null) {
                existing.mask = existing.mask or typeMask
            } else {
                val deathHandle = try {
                    token.linkDeathHandle { release(token) }
                } catch (_: RemoteException) {
                    return false
                }
                leases[token] = Entry(typeMask, deathHandle)
            }

            val active = activeMaskLocked()
            val needApply = !startedForeground || (typeMask and appliedMask.inv()) != 0
            if (needApply) {
                val applied = applyForAcquireLocked(active)
                if (!applied) {
                    rollbackAcquireLocked(token, previousMask)
                    return false
                }
            } else {
                graceMask = graceMask and active.inv()
                if (graceMask == 0) cancelGraceLocked()
            }
            return true
        }
    }

    fun release(token: IBinder) {
        synchronized(lock) {
            val removed = leases.remove(token) ?: return
            removed.deathHandle.close()
            if (closed) return
            val active = activeMaskLocked()
            val dropped = appliedMask and active.inv()
            if (dropped != 0) {
                graceMask = graceMask or dropped
                scheduleGraceLocked()
            }
        }
    }

    override fun close() {
        synchronized(lock) {
            closed = true
            cancelGraceLocked()
            for (entry in leases.values) {
                entry.deathHandle.close()
            }
            leases.clear()
        }
    }

    private fun applyForAcquireLocked(active: Int): Boolean {
        val withGrace = active or graceMask
        if (applyForeground(withGrace)) {
            appliedMask = withGrace
            startedForeground = true
            graceMask = graceMask and active.inv()
            if (graceMask == 0) cancelGraceLocked()
            return true
        }
        if (graceMask != 0 && withGrace != active) {
            cancelGraceLocked()
            if (applyForeground(active)) {
                appliedMask = active
                startedForeground = true
                return true
            }
        }
        return false
    }

    private fun rollbackAcquireLocked(token: IBinder, previousMask: Int?) {
        if (previousMask != null) {
            leases[token]?.mask = previousMask
        } else {
            val added = leases.remove(token) ?: return
            added.deathHandle.close()
        }
    }

    private fun scheduleGraceLocked() {
        graceJob?.cancel()
        graceJob = scope.launch {
            delay(graceDuration)
            expireGrace()
        }
    }

    private fun cancelGraceLocked() {
        graceJob?.cancel()
        graceJob = null
        graceMask = 0
    }

    private fun expireGrace() {
        synchronized(lock) {
            if (closed) return
            graceJob = null
            graceMask = 0
            val active = activeMaskLocked()
            if (startedForeground && active != appliedMask && applyForeground(active)) {
                appliedMask = active
            }
        }
    }

    private fun activeMaskLocked(): Int {
        var mask = 0
        for (entry in leases.values) {
            mask = mask or entry.mask
        }
        return mask
    }

    companion object {
        val DEFAULT_GRACE_DURATION: Duration = 5.seconds
    }
}
