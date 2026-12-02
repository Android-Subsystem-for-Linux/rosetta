package com.github.rosetta.spi

import android.content.Context
import com.github.rosetta.spi.parcel.WorkerLaunch
import kotlinx.coroutines.CoroutineScope

class WorkerEnvironment(
    val context: Context,
    val launch: WorkerLaunch,
    val scope: CoroutineScope,
    val terminate: () -> Unit,
    private val retain: () -> AutoCloseable,
) {
    /** A Worker that must outlive a Supervisor restart retains its own Service until it closes. */
    fun retainSelf(): AutoCloseable = retain()
}
