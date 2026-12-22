package com.github.asl.process

import android.os.Parcelable
import kotlin.time.Duration

/** Lifecycle launch and reclamation policy declared by a [RoleFactory]. */
sealed interface RoleLaunchPolicy<out Arguments : Parcelable> {
    /** Spawned explicitly per request; Boss does not auto-start or share instances. */
    data object OnDemand : RoleLaunchPolicy<Nothing>

    /** Boss maintains one top-level Employee named after the role key and restarts it on death. */
    data class Persistent<Arguments : Parcelable>(val arguments: Arguments) :
        RoleLaunchPolicy<Arguments>

    /**
     * On-demand shared top-level Employee started via [EmployeeHost.ensureSingleton].
     * When [idleTimeout] is non-null, [EmployeeService] automatically terminates the process after
     * [Role.isIdle] remains true for [idleTimeout]; pressure [Role.trim] terminates immediately
     * when idle.
     */
    data class SharedSingleton<Arguments : Parcelable>(
        val arguments: Arguments,
        val idleTimeout: Duration? = null,
    ) : RoleLaunchPolicy<Arguments>
}
