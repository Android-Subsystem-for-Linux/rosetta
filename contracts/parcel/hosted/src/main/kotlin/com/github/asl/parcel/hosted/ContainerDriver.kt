package com.github.asl.parcel.hosted

import android.content.Context

/**
 * Host-side SPI contributed by optional container feature modules (such as display, audio, codec,
 * camera, bluetooth, or tpm) to plan auxiliary Employee launches and clean up per-container state.
 */
interface ContainerDriver {
    /** Stable feature identifier matching the Split APK module name (e.g. `"display"`, `"tpm"`). */
    val id: String

    /**
     * Evaluates OCI container [annotations] and returns the auxiliary Employee launch plan needed
     * for [containerId], or `null` when this driver is not requested.
     */
    fun plan(
        containerId: String,
        annotations: Map<String, String>,
        isSubcontainer: Boolean,
    ): DriverPlan?

    /** Cleans up any persistent per-container host state after [containerId] is removed. */
    fun onContainerRemoved(context: Context, containerId: String) = Unit
}
