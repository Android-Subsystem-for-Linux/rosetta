package com.github.asl.process

import android.os.Parcelable
import kotlin.time.Duration

/** Lifecycle launch and reclamation policy declared by an [EmployeeFactory]. */
sealed interface EmployeeLaunchPolicy<out Arguments : Parcelable> {
    /** Spawned explicitly per request; Supervisor does not auto-start or share instances. */
    data object OnDemand : EmployeeLaunchPolicy<Nothing>

    /** Supervisor maintains one top-level Employee named after the type and restarts it on death. */
    data class Persistent<Arguments : Parcelable>(val arguments: Arguments) :
        EmployeeLaunchPolicy<Arguments>

    /**
     * On-demand shared top-level Employee started via [EmployeeHost.ensureSingleton].
     * When [idleTimeout] is non-null, [EmployeeService] automatically terminates the process after
     * [EmployeeService.isIdle] remains true for [idleTimeout]; pressure `trim()` terminates
     * immediately when idle.
     */
    data class SharedSingleton<Arguments : Parcelable>(
        val arguments: Arguments,
        val idleTimeout: Duration? = null,
    ) : EmployeeLaunchPolicy<Arguments>
}
