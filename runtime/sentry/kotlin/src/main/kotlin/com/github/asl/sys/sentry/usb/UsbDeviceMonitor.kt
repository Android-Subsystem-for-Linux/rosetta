package com.github.asl.sys.sentry.usb

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.util.Log
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import com.github.asl.foundation.os.QueuedWork
import com.github.asl.sys.sentry.gobind.proxy.USBDeviceSnapshot
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Tracks attached Android USB devices via [UsbManager.getDeviceList] and dynamic
 * `ACTION_USB_DEVICE_ATTACHED` / `ACTION_USB_DEVICE_DETACHED` broadcasts without declaring
 * manifest intent-filters that hijack unrelated system USB plug-ins.
 */
internal class UsbDeviceMonitor(
    private val context: Context,
    private val manager: UsbManager,
    private val onAttached: (USBDeviceSnapshot) -> Unit,
    private val onDetached: (Int) -> Unit,
) : AutoCloseable {
    private val devices = ConcurrentHashMap<Int, UsbDevice>()
    private val registered = AtomicBoolean(false)

    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context?, intent: Intent?) {
            val action = intent?.action ?: return
            val device = IntentCompat.getParcelableExtra(
                intent,
                UsbManager.EXTRA_DEVICE,
                UsbDevice::class.java,
            ) ?: return
            when (action) {
                UsbManager.ACTION_USB_DEVICE_ATTACHED -> handleAttached(device)
                UsbManager.ACTION_USB_DEVICE_DETACHED -> handleDetached(device)
            }
        }
    }

    /** Registers hotplug broadcasts first, then captures the initial attached device table. */
    fun start(): List<USBDeviceSnapshot> {
        val filter = IntentFilter().apply {
            addAction(UsbManager.ACTION_USB_DEVICE_ATTACHED)
            addAction(UsbManager.ACTION_USB_DEVICE_DETACHED)
        }
        if (registered.compareAndSet(false, true)) {
            // System protected broadcasts require RECEIVER_EXPORTED across API 29-37 so OEM
            // USB services can deliver hotplug intents without Exported Denial.
            ContextCompat.registerReceiver(
                context,
                receiver,
                filter,
                null,
                QueuedWork.handler,
                ContextCompat.RECEIVER_EXPORTED,
            )
        }
        val list = runCatching { manager.deviceList.values.toList() }.getOrElse { err ->
            Log.w(TAG, "UsbManager.getDeviceList failed", err)
            emptyList()
        }
        val snapshots = ArrayList<USBDeviceSnapshot>(list.size)
        for (device in list) {
            devices[device.deviceId] = device
            snapshots.add(UsbDeviceMapper.toSnapshot(device, manager))
        }
        return snapshots
    }

    fun findDevice(deviceId: Int): UsbDevice? {
        val live = runCatching { manager.deviceList.values }.getOrElse { err ->
            Log.w(TAG, "UsbManager.getDeviceList failed during findDevice($deviceId)", err)
            return devices[deviceId]
        }
        var found: UsbDevice? = null
        for (device in live) {
            devices[device.deviceId] = device
            if (device.deviceId == deviceId) {
                found = device
            }
        }
        if (found == null) {
            devices.remove(deviceId)
        }
        return found
    }

    private fun handleAttached(device: UsbDevice) {
        val live = runCatching {
            manager.deviceList.values.firstOrNull { it.deviceId == device.deviceId }
        }.getOrElse { err ->
            Log.w(TAG, "UsbManager.getDeviceList failed during attach(${device.deviceId})", err)
            null
        } ?: return
        devices[live.deviceId] = live
        onAttached(UsbDeviceMapper.toSnapshot(live, manager))
    }

    private fun handleDetached(device: UsbDevice) {
        devices.remove(device.deviceId)
        onDetached(device.deviceId)
    }

    override fun close() {
        if (registered.compareAndSet(true, false)) {
            runCatching { context.unregisterReceiver(receiver) }.onFailure {}
        }
        devices.clear()
    }

    private companion object {
        const val TAG = "AslSentryUsb"
    }
}
