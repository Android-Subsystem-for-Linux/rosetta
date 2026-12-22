package com.github.asl.sys.audio

import android.content.Context
import android.media.AudioManager
import android.os.IBinder
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.RoleKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ManagedSessionRole
import com.github.asl.process.SingletonRoleFactory
import com.github.asl.process.RoleFactory
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CoroutineScope

/**
 * On-demand shared top-level audio server for containers declaring `dev.asl.audio=true`. Keeping
 * one PulseAudio core and one Oboe output/input pipeline mixes concurrent container playback and
 * capture natively under a single Android audio focus lease without loading native audio into
 * Sentry processes.
 */
class AudioRole(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    ManagedSessionRole<EmptyArgument, AudioControl>(arguments, environment) {
    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : SingletonRoleFactory<AudioControl>(KEY) {
        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            AudioRole(arguments, environment)

        override fun asBinder(endpoint: AudioControl, scope: CoroutineScope): IBinder =
            AudioControlBinder.asBinder(endpoint, scope)
    }

    override val logTag: String get() = TAG

    override val endpoint: AudioControl = object : AudioControl {
        override suspend fun socketPath(): String {
            awaitSession()
            return socketFile(applicationContext).absolutePath
        }
    }

    override suspend fun openSession(): Session {
        val manager = checkNotNull(applicationContext.getSystemService(AudioManager::class.java)) {
            "AudioManager unavailable"
        }
        return AudioSession.open(manager, socketFile(applicationContext), environment)
    }

    companion object {
        internal const val TAG = "AslAudio"
        val KEY = RoleKey("audio")

        /** The host source directory of an OCI bind exposing the global PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/audio/pulse")

        /** The host Unix socket path served by the shared [AudioRole]. */
        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "native")
    }
}
