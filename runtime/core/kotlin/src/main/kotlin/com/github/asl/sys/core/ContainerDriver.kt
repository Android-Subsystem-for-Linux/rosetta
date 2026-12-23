package com.github.asl.sys.core

import android.content.Context
import android.os.IBinder

/**
 * Host-side SPI contributed by optional container feature modules (display, audio, codec, camera,
 * bluetooth, tpm, inference) to plan auxiliary Employee launches and clean up per-container state.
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

    /**
     * Invoked synchronously before Sentry boots [containerId] once the shared singleton Employee
     * planned by this driver is READY, allowing per-container socket/resource binding without races.
     */
    suspend fun onSingletonReady(endpoint: IBinder, containerId: String) = Unit

    /**
     * Invoked when [containerId] stops (`docker stop`), allowing drivers to unbind per-container
     * runtime sessions from a live shared singleton while preserving persistent container data.
     */
    suspend fun onContainerStopped(
        context: Context,
        containerId: String,
        peeker: SingletonPeeker,
    ) = Unit

    /**
     * Cleans up any persistent per-container host state after [containerId] is removed (`docker rm`).
     */
    fun onContainerRemoved(
        context: Context,
        containerId: String,
        dispatcher: SingletonDispatcher,
    ) = Unit

    companion object {
        /** Parses a strict `"true"`/`"false"` OCI boolean annotation, rejecting any other value. */
        fun parseBooleanFlag(annotations: Map<String, String>, key: String): Boolean? =
            when (val raw = annotations[key]) {
                null -> null
                "true" -> true
                "false" -> false
                else -> throw IllegalArgumentException("Invalid $key value: $raw")
            }

        /**
         * Validates a boolean feature annotation, optional companion annotation requirement, and
         * subcontainer policy; returns `true` when the feature is requested and allowed.
         */
        fun requireEnabled(
            annotations: Map<String, String>,
            key: String,
            isSubcontainer: Boolean,
            allowSubcontainer: Boolean = false,
            companionKey: String? = null,
        ): Boolean {
            if (parseBooleanFlag(annotations, key) != true) {
                if (companionKey != null) {
                    require(annotations[companionKey] == null) {
                        "$companionKey requires $key=true"
                    }
                }
                return false
            }
            require(allowSubcontainer || !isSubcontainer) { "Subcontainers cannot enable $key" }
            return true
        }
    }
}
