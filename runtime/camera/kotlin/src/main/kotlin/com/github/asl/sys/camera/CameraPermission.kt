package com.github.asl.sys.camera

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import com.github.asl.foundation.os.RuntimePermission
import com.google.auto.service.AutoService

/** Declares runtime camera permission for [CameraService] capture (`/dev/video0..N`). */
@AutoService(RuntimePermission::class)
class CameraPermission : RuntimePermission {
    override val id: String = ID
    override val order: Int = ORDER

    override fun isApplicable(context: Context): Boolean =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)

    override fun requiredPermissions(context: Context): List<String> =
        listOf(Manifest.permission.CAMERA)

    companion object {
        const val ID = "camera"
        const val ORDER = 400
    }
}
