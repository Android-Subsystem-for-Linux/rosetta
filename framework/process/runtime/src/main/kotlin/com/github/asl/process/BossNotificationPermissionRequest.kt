package com.github.asl.process

import android.Manifest
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.annotation.ChecksSdkIntAtLeast
import com.github.asl.foundation.RuntimePermissionRequest
import com.google.auto.service.AutoService

/**
 * Declares Android 13+ notification permission for [BossService]'s running-status foreground
 * service.
 */
@AutoService(RuntimePermissionRequest::class)
class BossNotificationPermissionRequest : RuntimePermissionRequest {
    override val id: String = ID
    override val order: Int = ORDER

    @ChecksSdkIntAtLeast(api = Build.VERSION_CODES.TIRAMISU)
    override fun isApplicable(context: Context): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU

    override fun requiredPermissions(context: Context): List<String> =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            listOf(Manifest.permission.POST_NOTIFICATIONS)
        } else {
            emptyList()
        }

    override suspend fun onResult(context: Context, granted: Map<String, Boolean>) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            granted[Manifest.permission.POST_NOTIFICATIONS] == true
        ) {
            context.startForegroundService(Intent(context, BossService::class.java))
        }
    }

    companion object {
        const val ID = "notifications"
        const val ORDER = 100
    }
}
