package com.github.asl.sys.codec

import android.content.Context
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.ManagedSessionService
import com.github.asl.process.SingletonEmployeeFactory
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
 * via [com.github.asl.process.EmployeeLaunchPolicy.SharedSingleton] once all client connections
 * and active codec instances close.
 */
class CodecService : ManagedSessionService() {
    @AutoService(EmployeeFactory::class)
    class Factory : SingletonEmployeeFactory(TYPE, IDLE_TIMEOUT, ::CodecService)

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

    override suspend fun openSession(): Session {
        val dir = socketDirectory(applicationContext)
        check(dir.mkdirs() || dir.isDirectory) {
            "Failed to create codec socket directory ${dir.absolutePath}"
        }
        val sock = socketFile(applicationContext)
        val decoderHost = VideoDecoderHost()
        val (decoderCaps, encoderCaps) = withContext(Dispatchers.IO) {
            decoderHost.discoverHardwareCaps()
        }
        val session = NativeCodecSession.open(
            sock.absolutePath,
            decoderCaps,
            encoderCaps,
        )
        val sessionScope = CoroutineScope(
            scope.coroutineContext + SupervisorJob(scope.coroutineContext.job),
        )
        sessionScope.launch { decoderHost.run(session) }
        sessionScope.launch { collectCodecEvents(session) }
        return RunningCodec(session, sessionScope)
    }

    private suspend fun collectCodecEvents(session: NativeCodecSession) {
        while (true) {
            val event = session.nextCodecEvent() ?: break
            when (event) {
                is NativeCodecEvent.IdleChanged -> notifyIdleStateChanged()
            }
        }
    }

    companion object {
        private const val TAG = "AslCodec"
        val TYPE = EmployeeType("codec")
        val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/codec")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "video")
    }
}
