package com.github.asl.sys.camera

import android.content.Context
import android.util.Log
import com.github.asl.parcel.process.EmployeeType
import com.github.asl.process.EmployeeFactory
import com.github.asl.process.ManagedSessionService
import com.github.asl.process.SingletonEmployeeFactory
import com.google.auto.service.AutoService
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level camera bridge (`dev.asl.camera=true`) serving Sentry `/dev/video0..N`
 * clients over `<dataDir>/run/camera/camera` (P2P D-Bus `dev.asl.Camera1`). Startup only caches
 * read-only `CameraManager` metadata and never initializes CameraX or opens Android camera hardware
 * until a client invokes `VIDIOC_STREAMON`.
 */
class CameraService : ManagedSessionService() {
    @AutoService(EmployeeFactory::class)
    class Factory : SingletonEmployeeFactory(TYPE, IDLE_TIMEOUT, ::CameraService)

    override val logTag: String get() = TAG

    override suspend fun openSession(): Session {
        val dir = socketDirectory(applicationContext)
        withContext(Dispatchers.IO) {
            check(dir.mkdirs() || dir.isDirectory) {
                "Failed to create camera socket directory ${dir.absolutePath}"
            }
        }
        val cameras = withContext(Dispatchers.IO) {
            CameraDeviceDiscovery.discover(applicationContext)
        }
        if (Log.isLoggable(TAG, Log.INFO)) {
            Log.i(TAG, "Discovered ${cameras.size} Android camera(s) without opening hardware")
        }
        return CameraSessionHost.open(
            appContext = applicationContext,
            lifecycleOwner = this,
            socketFile = socketFile(applicationContext),
            cameras = cameras,
            parentScope = scope,
            acquireForegroundService = ::acquireForegroundService,
            notifyIdleStateChanged = ::notifyIdleStateChanged,
        )
    }

    companion object {
        internal const val TAG = "AslCamera"
        val TYPE = EmployeeType("camera")
        private val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/camera")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "camera")
    }
}
