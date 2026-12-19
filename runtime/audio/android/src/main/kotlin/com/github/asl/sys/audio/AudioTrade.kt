package com.github.asl.sys.audio

import android.content.Context
import android.media.AudioManager
import android.os.IBinder
import android.util.Log
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.TradeLaunchPolicy
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi

/**
 * On-demand shared top-level audio server for containers declaring `dev.asl.audio=true`. Keeping
 * one PulseAudio core and one Oboe output/input pipeline mixes concurrent container playback and
 * capture natively under a single Android audio focus lease without loading native audio into
 * Sentry processes.
 */
class AudioTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    Trade<EmptyArgument, AudioControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<EmptyArgument, AudioControl> {
        override val key = KEY
        override val argumentsType = EmptyArgument::class.java
        override val argumentsSerializer = EmptyArgument.serializer()
        override val launchPolicy = TradeLaunchPolicy.SharedSingleton(EmptyArgument)

        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            AudioTrade(arguments, environment)

        override fun asClient(binder: IBinder): AudioControl = AudioControlBinder.asClient(binder)

        override fun asBinder(endpoint: AudioControl, scope: CoroutineScope): IBinder =
            AudioControlBinder.asBinder(endpoint, scope)
    }

    private val sessionReady = CompletableDeferred<AudioSession>()

    // Keeps the shared PulseAudio server alive across Boss restarts.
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
            AudioSession.open(manager, socketFile(applicationContext), environment)
        } catch (error: Throwable) {
            sessionReady.completeExceptionally(error)
            throw error
        }
        if (!sessionReady.complete(opened)) {
            opened.close()
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override val isIdle: Boolean
        get() = sessionReady.isCompleted &&
            sessionReady.getCompletionExceptionOrNull() == null &&
            sessionReady.getCompleted().isIdle

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() {
        sessionReady.cancel()
        if (sessionReady.isCompleted && sessionReady.getCompletionExceptionOrNull() == null) {
            sessionReady.getCompleted().close()
        }
    }

    companion object {
        internal const val TAG = "AslAudio"
        val KEY = TradeKey("audio")

        /** The host source directory of an OCI bind exposing the global PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/audio/pulse")

        /** The host Unix socket path served by the shared [AudioTrade]. */
        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "native")
    }
}
