package com.github.asl.foundation.os

import android.content.Context
import android.content.pm.PackageManager

/**
 * Framework SPI allowing framework and runtime modules (Supervisor notifications, Bluetooth,
 * microphone, camera, etc.) to declare Android runtime permissions they require without coupling to
 * App UI.
 */
interface RuntimePermission {
    /** Stable unique identifier used for deterministic ordering and App presentation lookup. */
    val id: String

    /** Ascending presentation order in permission status lists. */
    val order: Int get() = DEFAULT_ORDER

    /** Whether this capability is applicable on the current device and Android API level. */
    fun isApplicable(context: Context): Boolean = true

    /** Android runtime permissions required on the current API level. */
    fun requiredPermissions(context: Context): List<String>

    /** Returns the subset of [requiredPermissions] not currently granted by Android. */
    fun missingPermissions(context: Context): List<String> = requiredPermissions(context)
        .distinct()
        .filter { context.checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }

    /** Returns true when every required permission is currently granted by Android. */
    fun isGranted(context: Context): Boolean = missingPermissions(context).isEmpty()

    /**
     * Invoked on the resumed main thread after one or more of this capability's required
     * permissions transition from ungranted to granted (whether via Android's runtime prompt or
     * after returning from System Settings).
     */
    suspend fun onGranted(context: Context) = Unit

    companion object {
        const val DEFAULT_ORDER = 1000
    }
}
