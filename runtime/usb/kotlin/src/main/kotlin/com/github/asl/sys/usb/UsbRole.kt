package com.github.asl.sys.usb

import android.content.Context
import android.os.IBinder
import com.github.asl.parcel.process.EmptyArgument
import com.github.asl.parcel.process.RoleKey
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ManagedSessionRole
import com.github.asl.process.RoleFactory
import com.github.asl.process.SingletonRoleFactory
import com.google.auto.service.AutoService
import java.io.File
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/**
 * On-demand shared top-level USB passthrough bridge (`dev.asl.usb=true`) serving Sentry
 * `/dev/bus/usb/<BBB>/<DDD>` clients over `<dataDir>/run/usb/usb.sock` (P2P D-Bus `dev.asl.Usb1`).
 */
class UsbRole(arguments: EmptyArgument, environment: EmployeeEnvironment) :
    ManagedSessionRole<EmptyArgument, UsbControl>(arguments, environment) {
    @AutoService(RoleFactory::class)
    @SuppressWarnings("rawtypes") // AutoService's SPI class literal erases the generic arguments.
    class Factory : SingletonRoleFactory<UsbControl>(KEY, IDLE_TIMEOUT) {
        override fun create(arguments: EmptyArgument, environment: EmployeeEnvironment) =
            UsbRole(arguments, environment)

        override fun asBinder(endpoint: UsbControl, scope: CoroutineScope): IBinder =
            UsbControlBinder.asBinder(endpoint, scope)
    }

    override val logTag: String get() = TAG

    override val endpoint: UsbControl = object : UsbControl {
        override suspend fun socketPath(): String {
            awaitSession()
            return socketFile(applicationContext).absolutePath
        }
    }

    override suspend fun openSession(): Session {
        val dir = socketDirectory(applicationContext)
        withContext(Dispatchers.IO) {
            check(dir.isDirectory || dir.mkdirs()) {
                "Failed to create usb socket directory ${dir.absolutePath}"
            }
        }
        return UsbSessionHost.open(socketFile(applicationContext), environment)
    }

    companion object {
        internal const val TAG = "AslUsb"
        val KEY = RoleKey("usb")
        private val IDLE_TIMEOUT = 60.seconds

        @JvmStatic
        fun socketDirectory(context: Context): File = File(context.dataDir, "run/usb")

        @JvmStatic
        fun socketFile(context: Context): File = File(socketDirectory(context), "usb.sock")
    }
}
