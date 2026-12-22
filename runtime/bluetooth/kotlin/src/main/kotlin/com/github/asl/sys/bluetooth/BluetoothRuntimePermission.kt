package com.github.asl.sys.bluetooth

import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.IBinder
import android.util.Log
import com.github.asl.foundation.os.RuntimePermission
import com.github.asl.process.BossBinder
import com.github.asl.process.BossService
import com.google.auto.service.AutoService
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull

/** Declares runtime Bluetooth permissions for [BluetoothTrade] across Android 10–17 (API 29–37). */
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
            refreshRunningTrade(context.applicationContext)
        }
    }

    private suspend fun refreshRunningTrade(appContext: Context) {
        val connected = CompletableDeferred<IBinder?>()
        val connection = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, service: IBinder) {
                deliver(service)
            }

            override fun onServiceDisconnected(name: ComponentName) = Unit

            override fun onBindingDied(name: ComponentName) {
                deliver(null)
            }

            override fun onNullBinding(name: ComponentName) {
                deliver(null)
            }

            private fun deliver(binder: IBinder?) {
                if (!connected.complete(binder)) {
                    Log.d(BluetoothTrade.TAG, "Ignoring late BossService binding callback")
                }
            }
        }
        var bound = false
        try {
            val intent = Intent(appContext, BossService::class.java)
            bound = appContext.bindService(intent, connection, 0)
            if (!bound) return
            val refreshed = withTimeoutOrNull(BOSS_BIND_TIMEOUT) {
                val binder = connected.await() ?: return@withTimeoutOrNull false
                val endpoint = BossBinder.asClient(binder)
                    .find(BluetoothTrade.KEY.value)
                    ?.endpoint
                    ?: return@withTimeoutOrNull false
                BluetoothControlBinder.asClient(endpoint).refreshAdapter()
                true
            }
            if (refreshed == null) {
                Log.d(BluetoothTrade.TAG, "BossService unavailable; skipping Bluetooth refresh")
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (error: Exception) {
            Log.w(
                BluetoothTrade.TAG,
                "Failed to refresh BluetoothTrade after permission grant",
                error,
            )
        } finally {
            if (bound) {
                runCatching { appContext.unbindService(connection) }.onFailure {}
            }
        }
    }

    companion object {
        const val ID = "bluetooth"
        const val ORDER = 200
        private val BOSS_BIND_TIMEOUT = 3.seconds
    }
}
