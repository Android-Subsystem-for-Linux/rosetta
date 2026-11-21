package com.github.rosetta.workers

import android.content.Context
import android.os.IBinder

/**
 * A caller component hosted in the :supervisor process for the lifetime of SupervisorService.
 * Implementations register with `@AutoService(SupervisorPlugin::class)` and reach containers
 * only through the public [ISupervisor] they are started with.
 */
interface SupervisorPlugin {
    /** Stable name that clients pass to [ISupervisor.plugin]. */
    val name: String

    /** Runs once after Supervisor recovery and returns the plugin's own Binder interface. */
    suspend fun start(context: Context, supervisor: ISupervisor): IBinder

    /** Releases the plugin before Supervisor closes its managers. Containers keep running. */
    suspend fun close()
}
