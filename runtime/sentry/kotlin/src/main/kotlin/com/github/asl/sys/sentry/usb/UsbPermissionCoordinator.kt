package com.github.asl.sys.sentry.usb

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Process
import android.util.Log
import androidx.core.content.ContextCompat
import com.github.asl.foundation.os.QueuedWork
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Android `UsbManager.requestPermission` + `BroadcastReceiver` shell delegating single-flight
 * coalescing, prompt serialization, and denial/timeout backoff to [UsbPermissionGate].
 */
internal class UsbPermissionCoordinator private constructor(
    private val context: Context,
    private val manager: UsbManager,
    private val action: String,
    private val receiver: BroadcastReceiver,
    private val gate: UsbPermissionGate,
) : AutoCloseable {
    private val registered = AtomicBoolean(true)

    suspend fun ensurePermission(
        device: UsbDevice,
        isAttached: () -> Boolean = { true },
    ): Boolean = gate.ensurePermission(
        deviceId = device.deviceId,
        hasPermission = { manager.hasPermission(device) },
        isAttached = isAttached,
        dispatchPrompt = { reqId -> dispatchPrompt(device, reqId) },
    )

    fun onDeviceDetached(deviceId: Int) = gate.onDeviceDetached(deviceId)

    override fun close() {
        if (registered.compareAndSet(true, false)) {
            runCatching { context.unregisterReceiver(receiver) }.onFailure {}
        }
        gate.close()
    }

    private fun dispatchPrompt(device: UsbDevice, reqId: Int) {
        val flags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
        } else {
            PendingIntent.FLAG_UPDATE_CURRENT
        }
        val intent = Intent(action).apply {
            `package` = context.packageName
            identifier = reqId.toString()
            putExtra(EXTRA_REQUEST_ID, reqId)
        }
        try {
            val pi = PendingIntent.getBroadcast(context, reqId, intent, flags)
            manager.requestPermission(device, pi)
        } catch (err: Throwable) {
            Log.w(TAG, "USB permission prompt failed for deviceId=${device.deviceId}", err)
            throw err
        }
    }

    companion object {
        private const val TAG = "AslSentryUsb"
        private const val EXTRA_REQUEST_ID = "com.github.asl.sys.sentry.usb.REQUEST_ID"

        fun create(context: Context, manager: UsbManager): UsbPermissionCoordinator {
            val action = uniqueUsbPermissionAction(context.packageName, Process.myPid())
            val gate = UsbPermissionGate()
            val receiver = object : BroadcastReceiver() {
                override fun onReceive(ctx: Context?, intent: Intent?) {
                    if (intent?.action != action) return
                    val reqId = intent.getIntExtra(EXTRA_REQUEST_ID, -1)
                    if (reqId <= 0) return
                    val granted = intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false)
                    gate.onPermissionResult(reqId, granted)
                }
            }
            ContextCompat.registerReceiver(
                context,
                receiver,
                IntentFilter(action),
                null,
                QueuedWork.handler,
                ContextCompat.RECEIVER_NOT_EXPORTED,
            )
            return UsbPermissionCoordinator(context, manager, action, receiver, gate)
        }
    }
}
