package com.github.asl.sys.camera

import android.content.Context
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
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level camera bridge (`dev.asl.camera=true`) serving Sentry `/dev/video0..N`
 * clients over `<dataDir>/run/camera/camera` (P2P D-Bus `dev.asl.Camera1`). Startup only caches
 * read-only `CameraManager` metadata and never initializes CameraX or opens Android camera hardware
 * until a client invokes `VIDIOC_STREAMON`.
 */
class CameraTrade(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    Trade<EmptyArgument, CameraControl>(arguments, environment) {
    @AutoService(TradeFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : TradeFactory<EmptyArgument, CameraControl> {
        override val key = KEY
        override val argumentsType = EmptyArgument::class.java
        override val argumentsSerializer = EmptyArgument.serializer()
        override val launchPolicy =
            TradeLaunchPolicy.SharedSingleton(EmptyArgument, idleTimeout = IDLE_TIMEOUT)

        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            CameraTrade(arguments, environment)

        override fun asClient(binder: IBinder): CameraControl = CameraControlBinder.asClient(binder)

        override fun asBinder(endpoint: CameraControl, scope: CoroutineScope): IBinder =
            CameraControlBinder.asBinder(endpoint, scope)
    }

    private val ready = CompletableDeferred<CameraSessionHost>()

    // Keeps the shared camera bridge alive across Boss restarts while streams are active.
    override val retainSelf: Boolean = true

    override val endpoint: CameraControl = object : CameraControl {
        override suspend fun socketPath(): String {
            ready.await()
            return socketFile(applicationContext).absolutePath
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override val isIdle: Boolean
        get() = ready.isCompleted &&
            ready.getCompletionExceptionOrNull() == null &&
            ready.getCompleted().isIdle

    override suspend fun bound() {
        val opened = try {
            val dir = socketDirectory(applicationContext)
            withContext(Dispatchers.IO) {
                check(dir.isDirectory || dir.mkdirs()) {
                    "Failed to create camera socket directory ${dir.absolutePath}"
                }
            }
            val cameras = withContext(Dispatchers.IO) {
                CameraDeviceDiscovery.discover(applicationContext)
            }
            if (Log.isLoggable(TAG, Log.INFO)) {
                Log.i(TAG, "Discovered ${cameras.size} Android camera(s) without opening hardware")
            }
            CameraSessionHost.open(socketFile(applicationContext), cameras, environment)
        } catch (error: Throwable) {
            Log.e(TAG, "Failed to start CameraTrade", error)
            ready.completeExceptionally(error)
            throw error
        }
        if (ready.complete(opened)) {
            environment.notifyIdleStateChanged()
        } else {
            withContext(NonCancellable) { opened.close() }
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override suspend fun close() = withContext(NonCancellable) {
        ready.cancel()
        if (ready.isCompleted && ready.getCompletionExceptionOrNull() == null) {
            ready.getCompleted().close()
        }
    }

    companion object {
        internal const val TAG = "AslCamera"
        val KEY = TradeKey("camera")
        private val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/camera")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "camera")
    }
}
