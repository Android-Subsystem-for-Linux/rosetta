package com.github.asl.sys.codec

import android.content.Context
import android.os.IBinder
import android.util.Log
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.Trade
import com.github.asl.process.TradeFactory
import com.github.asl.process.TradeLaunchPolicy
import com.github.asl.sys.codec.bindings.NativeCodecEvent
import com.github.asl.sys.codec.bindings.NativeCodecSession
import com.google.auto.service.AutoService
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level hardware video codec service serving both `/dev/video32` (decode) and
 * `/dev/video33` (encode) over `<dataDir>/run/codec/video`. Automatically reclaimed after 60s idle
 * via [TradeLaunchPolicy.SharedSingleton] once all client connections and active codec instances
 * close.
 */
class CodecTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    Trade<EmptyArgument, CodecControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<EmptyArgument, CodecControl> {
        override val key = KEY
        override val argumentsType = EmptyArgument::class.java
        override val argumentsSerializer = EmptyArgument.serializer()
        override val launchPolicy = TradeLaunchPolicy.SharedSingleton(
            arguments = EmptyArgument,
            idleTimeout = IDLE_TIMEOUT,
        )

        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            CodecTrade(arguments, environment)

        override fun asClient(binder: IBinder): CodecControl = CodecControlBinder.asClient(binder)

        override fun asBinder(endpoint: CodecControl, scope: CoroutineScope): IBinder =
            CodecControlBinder.asBinder(endpoint, scope)
    }

    private class RunningCodec(
        val session: NativeCodecSession,
        val decoderHost: VideoDecoderHost,
        val sessionScope: CoroutineScope,
    )

    private val ready = CompletableDeferred<RunningCodec>()

    // Keeps the shared codec server alive across Boss restarts while clients are connected.
    override val retainSelf: Boolean = true

    override val endpoint: CodecControl = object : CodecControl {
        override suspend fun socketPath(): String {
            ready.await()
            return socketFile(applicationContext).absolutePath
        }
    }

    override suspend fun bound() {
        val started = try {
            startCodecServer()
        } catch (error: Throwable) {
            Log.e(TAG, "Failed to start CodecTrade native server", error)
            ready.completeExceptionally(error)
            throw error
        }
        if (ready.complete(started)) {
            environment.notifyIdleStateChanged()
        } else {
            withContext(NonCancellable) { teardown(started) }
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override val isIdle: Boolean
        get() = ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            ready.getCompleted().session.isIdle()

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() = withContext(NonCancellable) {
        ready.cancel()
        if (ready.isCompleted && ready.getCompletionExceptionOrNull() == null) {
            teardown(ready.getCompleted())
        }
    }

    private suspend fun startCodecServer(): RunningCodec {
        val dir = socketDirectory(applicationContext)
        check(dir.isDirectory || dir.mkdirs()) {
            "Failed to create codec socket directory ${dir.absolutePath}"
        }
        val sock = socketFile(applicationContext)
        val decoderHost = VideoDecoderHost()
        val (decoderCaps, encoderCaps) = withContext(Dispatchers.IO) {
            decoderHost.discoverHardwareCodecs() to decoderHost.discoverHardwareEncoders()
        }
        val session = NativeCodecSession.open(
            sock.absolutePath,
            decoderCaps,
            encoderCaps,
        )
        val sessionScope = CoroutineScope(SupervisorJob() + Dispatchers.Default)
        sessionScope.launch { decoderHost.run(session) }
        sessionScope.launch { collectCodecEvents(session) }
        return RunningCodec(session, decoderHost, sessionScope)
    }

    private suspend fun collectCodecEvents(session: NativeCodecSession) {
        while (true) {
            val event = session.nextCodecEvent() ?: break
            when (event) {
                is NativeCodecEvent.IdleChanged -> environment.notifyIdleStateChanged()
            }
        }
    }

    private suspend fun teardown(running: RunningCodec) {
        // Shut down native server while VideoDecoderHost is still running so active decoders
        // finish MediaCodec destroy commands cleanly before cancelling coroutines.
        running.session.shutdown()
        running.sessionScope.coroutineContext.job.cancelAndJoin()
        running.decoderHost.close()
        running.session.close()
    }

    companion object {
        private const val TAG = "AslCodec"
        val KEY = TradeKey("codec")
        val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/codec")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "video")
    }
}
