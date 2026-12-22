package com.github.asl.sys.camera

import android.content.Context
import android.os.IBinder
import android.util.Log
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.RoleKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ManagedSessionRole
import com.github.asl.process.SingletonRoleFactory
import com.github.asl.process.RoleFactory
import com.google.auto.service.AutoService
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level camera bridge (`dev.asl.camera=true`) serving Sentry `/dev/video0..N`
 * clients over `<dataDir>/run/camera/camera` (P2P D-Bus `dev.asl.Camera1`). Startup only caches
 * read-only `CameraManager` metadata and never initializes CameraX or opens Android camera hardware
 * until a client invokes `VIDIOC_STREAMON`.
 */
class CameraRole(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    ManagedSessionRole<EmptyArgument, CameraControl>(arguments, environment) {
    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : SingletonRoleFactory<CameraControl>(KEY, IDLE_TIMEOUT) {
        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            CameraRole(arguments, environment)

        override fun asBinder(endpoint: CameraControl, scope: CoroutineScope): IBinder =
            CameraControlBinder.asBinder(endpoint, scope)
    }

    override val logTag: String get() = TAG

    override val endpoint: CameraControl = object : CameraControl {
        override suspend fun socketPath(): String {
            awaitSession()
            return socketFile(applicationContext).absolutePath
        }
    }

    override suspend fun openSession(): Session {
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
        return CameraSessionHost.open(socketFile(applicationContext), cameras, environment)
    }

    companion object {
        internal const val TAG = "AslCamera"
        val KEY = RoleKey("camera")
        private val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/camera")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "camera")
    }
}
