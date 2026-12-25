package com.github.asl.sys.audio

import android.content.Context
import android.media.AudioManager
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.ManagedSessionService
import com.github.asl.process.SingletonEmployeeFactory
import com.google.auto.service.AutoService
import java.io.File

/**
 * On-demand shared top-level audio server for containers declaring `dev.asl.audio=true`. Keeping
 * one PulseAudio core and one Oboe output/input pipeline mixes concurrent container playback and
 * capture natively under a single Android audio focus lease without loading native audio into
 * Sentry processes.
 */
class AudioService : ManagedSessionService() {
    @AutoService(EmployeeFactory::class)
    class Factory : SingletonEmployeeFactory(TYPE, serviceFactory = ::AudioService)

    override val logTag: String get() = TAG

    override suspend fun openSession(): Session {
        val manager = checkNotNull(applicationContext.getSystemService(AudioManager::class.java)) {
            "AudioManager unavailable"
        }
        return AudioSession.open(
            appContext = applicationContext,
            manager = manager,
            path = socketFile(applicationContext),
            parentScope = scope,
            acquireForegroundService = ::acquireForegroundService,
        )
    }

    companion object {
        internal const val TAG = "AslAudio"
        val TYPE = EmployeeType("audio")

        /** The host source directory of an OCI bind exposing the global PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/audio/pulse")

        /** The host Unix socket path served by the shared [AudioService]. */
        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "native")
    }
}
