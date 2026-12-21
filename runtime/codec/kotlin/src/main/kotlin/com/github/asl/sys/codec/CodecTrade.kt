package com.github.asl.sys.codec

import android.content.Context
import android.os.IBinder
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.TradeKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ManagedSessionTrade
import com.github.asl.process.SingletonTradeFactory
import com.github.asl.process.TradeFactory
import com.github.asl.sys.codec.bindings.NativeCodecEvent
import com.github.asl.sys.codec.bindings.NativeCodecSession
import com.google.auto.service.AutoService
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level hardware video codec service serving both `/dev/video32` (decode) and
 * `/dev/video33` (encode) over `<dataDir>/run/codec/video`. Automatically reclaimed after 60s idle
 * via [com.github.asl.process.TradeLaunchPolicy.SharedSingleton] once all client connections and
 * active codec instances close.
 */
class CodecTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    ManagedSessionTrade<EmptyArgument, CodecControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : SingletonTradeFactory<CodecControl>(KEY, IDLE_TIMEOUT) {
        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            CodecTrade(arguments, environment)

        override fun asClient(binder: IBinder): CodecControl = CodecControlBinder.asClient(binder)

        override fun asBinder(endpoint: CodecControl, scope: CoroutineScope): IBinder =
            CodecControlBinder.asBinder(endpoint, scope)
    }

    private class RunningCodec(
        private val session: NativeCodecSession,
        private val sessionScope: CoroutineScope,
    ) : Session {
        override val isIdle: Boolean get() = session.isIdle()

        override suspend fun close() {
            // Shut down native server while VideoDecoderHost is still running so active decoders
            // finish MediaCodec destroy commands cleanly before cancelling coroutines.
            session.shutdown()
            sessionScope.coroutineContext.job.cancelAndJoin()
            session.close()
        }
    }

    override val logTag: String get() = TAG

    override val endpoint: CodecControl = object : CodecControl {
        override suspend fun socketPath(): String {
            awaitSession()
            return socketFile(applicationContext).absolutePath
        }
    }

    override suspend fun openSession(): Session {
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
        return RunningCodec(session, sessionScope)
    }

    private suspend fun collectCodecEvents(session: NativeCodecSession) {
        while (true) {
            val event = session.nextCodecEvent() ?: break
            when (event) {
                is NativeCodecEvent.IdleChanged -> environment.notifyIdleStateChanged()
            }
        }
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
