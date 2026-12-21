package com.github.asl.process

import android.Manifest
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.annotation.ChecksSdkIntAtLeast
import com.github.asl.foundation.os.RuntimePermission
import com.google.auto.service.AutoService

/**
 * Declares Android 13+ notification permission for [BossService]'s running-status foreground
 * service.
 */
@AutoService(RuntimePermission::class)
class BossNotificationPermission : RuntimePermission {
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

    override suspend fun onGranted(context: Context) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && isGranted(context)) {
            context.startForegroundService(Intent(context, BossService::class.java))
        }
    }

    companion object {
        const val ID = "notifications"
        const val ORDER = 100
    }
}
