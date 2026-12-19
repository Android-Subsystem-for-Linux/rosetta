package com.github.asl.sys.bluetooth

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import com.github.asl.foundation.RuntimePermissionRequest
import com.google.auto.service.AutoService

/** Declares runtime Bluetooth permissions for [BluetoothTrade] across Android 10–17 (API 29–37). */
@AutoService(RuntimePermissionRequest::class)
class BluetoothPermissionRequest : RuntimePermissionRequest {
    override val id: String = ID
    override val order: Int = ORDER

    override fun isApplicable(context: Context): Boolean {
        val pm = context.packageManager
        return pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH) ||
            pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE)
    }

    override fun requiredPermissions(context: Context): List<String> =
        BluetoothPermissions.requiredRuntimePermissions().toList()

    override fun onResult(context: Context, granted: Map<String, Boolean>) {
        if (granted.values.any { it }) {
            context.sendBroadcast(
                Intent(BluetoothPermissions.ACTION_PERMISSIONS_UPDATED)
                    .setPackage(context.packageName),
            )
        }
    }

    companion object {
        const val ID = "bluetooth"
        const val ORDER = 200
    }
}
