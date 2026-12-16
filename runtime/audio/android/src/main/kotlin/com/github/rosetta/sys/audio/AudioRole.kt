package com.github.rosetta.sys.audio

import android.content.Context
import android.media.AudioManager
import android.os.IBinder
import android.os.Parcelable
import android.util.Log
import com.github.rosetta.worker.Role
import com.github.rosetta.worker.RoleFactory
import com.github.rosetta.worker.WorkerEnvironment
import com.github.rosetta.worker.parcel.RoleKey
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.parcelize.Parcelize
import kotlinx.serialization.Serializable

/**
 * Persistent top-level audio server shared across all containers. Keeping one PulseAudio core and
 * one Oboe output stream mixes concurrent container playback natively under a single Android audio
 * focus lease without loading native audio into Sentry processes.
 */
class AudioRole(arguments: Arguments, environment: WorkerEnvironment) :
    Role<AudioRole.Arguments, AudioControl>(arguments, environment) {
    @Parcelize
    @Serializable
    data object Arguments : Parcelable

    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : RoleFactory<Arguments, AudioControl> {
        override val key = KEY
        override val argumentsType = Arguments::class.java
        override val argumentsSerializer = Arguments.serializer()
        override val persistentArguments = Arguments

        override fun create(arguments: Arguments, environment: WorkerEnvironment) =
            AudioRole(arguments, environment)

        override fun asClient(binder: IBinder): AudioControl = AudioControlBinder.asClient(binder)

        override fun asBinder(endpoint: AudioControl, scope: CoroutineScope): IBinder =
            AudioControlBinder.asBinder(endpoint, scope)
    }

    private val sessionReady = CompletableDeferred<AudioSession>()

    // Keeps the shared PulseAudio server alive across Supervisor restarts.
    override val retainSelf: Boolean = true

    override val endpoint: AudioControl = object : AudioControl {
        override suspend fun socketPath(): String {
            sessionReady.await()
            return socketFile(applicationContext).absolutePath
        }
    }

    override suspend fun bound() {
        val manager = applicationContext.getSystemService(AudioManager::class.java)
        if (manager == null) {
            Log.w(TAG, "AudioManager unavailable")
            sessionReady.completeExceptionally(IllegalStateException("AudioManager unavailable"))
            return
        }
        val opened = try {
            AudioSession.open(manager, socketFile(applicationContext), scope)
        } catch (error: Throwable) {
            sessionReady.completeExceptionally(error)
            throw error
        }
        if (!sessionReady.complete(opened)) {
            opened.close()
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() {
        sessionReady.cancel()
        if (sessionReady.isCompleted && !sessionReady.isCancelled) {
            sessionReady.getCompleted().close()
        }
    }

    companion object {
        internal const val TAG = "RosettaAudio"
        val KEY = RoleKey("audio")

        /** The host source directory of an OCI bind exposing the global PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.filesDir, "audio/pulse")

        /** The host Unix socket path served by the persistent [AudioRole]. */
        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "native")
    }
}
