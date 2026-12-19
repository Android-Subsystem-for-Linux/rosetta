package com.github.asl.foundation

import android.content.Context
import android.content.pm.PackageManager

/**
 * Framework SPI allowing runtime and framework modules (Boss notifications, Bluetooth, future
 * microphone/camera/USB subsystems) to declare optional Android runtime permissions without
 * coupling to App UI or presentation.
 */
interface RuntimePermissionRequest {
    /** Stable unique identifier used for persisted prompt tracking and App presentation lookup. */
    val id: String

    /** Ascending presentation order when multiple permissions are offered together. */
    val order: Int get() = DEFAULT_ORDER

    /** Whether this capability is applicable on the current device and Android API level. */
    fun isApplicable(context: Context): Boolean = true

    /** Android runtime permissions required on the current API level. */
    fun requiredPermissions(context: Context): List<String>

    /** Returns true when every required permission is already granted. */
    fun isGranted(context: Context): Boolean = requiredPermissions(context).all {
        context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED
    }

    /**
     * Invoked on the resumed main thread after the system permission prompt finishes, allowing the
     * owning subsystem to react (for example starting a foreground service or refreshing a
     * persistent Employee process).
     */
    suspend fun onResult(context: Context, granted: Map<String, Boolean>) = Unit

    companion object {
        const val DEFAULT_ORDER = 1000
    }
}
