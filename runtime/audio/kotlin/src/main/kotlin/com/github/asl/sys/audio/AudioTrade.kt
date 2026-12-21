package com.github.asl.sys.audio

import android.content.Context
import android.media.AudioManager
import android.os.IBinder
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ManagedSessionTrade
import com.github.asl.process.SingletonTradeFactory
import com.github.asl.process.TradeFactory
import com.google.auto.service.AutoService
import java.io.File
import kotlinx.coroutines.CoroutineScope

/**
 * On-demand shared top-level audio server for containers declaring `dev.asl.audio=true`. Keeping
 * one PulseAudio core and one Oboe output/input pipeline mixes concurrent container playback and
 * capture natively under a single Android audio focus lease without loading native audio into
 * Sentry processes.
 */
class AudioTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    ManagedSessionTrade<EmptyArgument, AudioControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : SingletonTradeFactory<AudioControl>(KEY) {
        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            AudioTrade(arguments, environment)

        override fun asClient(binder: IBinder): AudioControl = AudioControlBinder.asClient(binder)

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
        val KEY = TradeKey("audio")

        /** The host source directory of an OCI bind exposing the global PulseAudio endpoint. */
        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/audio/pulse")

        /** The host Unix socket path served by the shared [AudioTrade]. */
        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "native")
    }
}
