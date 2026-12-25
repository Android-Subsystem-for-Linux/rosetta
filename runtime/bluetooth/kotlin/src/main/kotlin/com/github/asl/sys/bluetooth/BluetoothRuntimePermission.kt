package com.github.asl.sys.bluetooth

import android.content.Context
import android.content.pm.PackageManager
import android.util.Log
import com.github.asl.foundation.os.RuntimePermission
import com.github.asl.process.SupervisorClient
import com.google.auto.service.AutoService
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException

/** Declares runtime Bluetooth permissions for [BluetoothService] across Android 10–17 (API 29–37). */
@AutoService(RuntimePermission::class)
class BluetoothRuntimePermission : RuntimePermission {
    override val id: String = ID
    override val order: Int = ORDER

    override fun isApplicable(context: Context): Boolean {
        val pm = context.packageManager
        return pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH) ||
            pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE)
    }

    override fun requiredPermissions(context: Context): List<String> =
        BluetoothPermissions.requiredRuntimePermissions().toList()

    override suspend fun onGranted(context: Context) {
        val hasAny = requiredPermissions(context).any {
            context.checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED
        }
        if (hasAny) {
            refreshRunningService(context.applicationContext)
        }
    }

    private suspend fun refreshRunningService(appContext: Context) {
        try {
            val refreshed = SupervisorClient.withSupervisorIfRunning(
                appContext,
                SUPERVISOR_BIND_TIMEOUT,
            ) { supervisor ->
                val endpoint = supervisor.find(BluetoothService.TYPE.value)?.endpoint
                    ?: return@withSupervisorIfRunning false
                BluetoothControlBinder.asClient(endpoint).refreshAdapter()
                true
            }
            if (refreshed == null) {
                Log.d(
                    BluetoothService.TAG,
                    "SupervisorService unavailable; skipping Bluetooth refresh",
                )
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (error: Exception) {
            Log.w(
                BluetoothService.TAG,
                "Failed to refresh BluetoothService after permission grant",
                error,
            )
        }
    }

    companion object {
        const val ID = "bluetooth"
        const val ORDER = 200
        private val SUPERVISOR_BIND_TIMEOUT = 3.seconds
    }
}
