package com.github.asl.sys.audio

import android.Manifest
import android.content.Context
import android.content.pm.PackageManager
import com.github.asl.foundation.os.RuntimePermission
import com.google.auto.service.AutoService

/** Declares runtime microphone permission for [AudioService] capture (`asl_input`). */
@AutoService(RuntimePermission::class)
class MicrophonePermission : RuntimePermission {
    override val id: String = ID
    override val order: Int = ORDER

    override fun isApplicable(context: Context): Boolean =
        context.packageManager.hasSystemFeature(PackageManager.FEATURE_MICROPHONE)

    override fun requiredPermissions(context: Context): List<String> =
        listOf(Manifest.permission.RECORD_AUDIO)

    companion object {
        const val ID = "microphone"
        const val ORDER = 300
    }
}
