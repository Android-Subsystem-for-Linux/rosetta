package com.github.asl.sys.sentry.usb

import android.content.Context
import android.content.pm.ServiceInfo
import android.hardware.usb.UsbManager
import android.os.ParcelFileDescriptor
import android.system.OsConstants
import android.util.Log
import com.github.asl.process.ForegroundLease
import com.github.asl.sys.sentry.gobind.proxy.USBDeviceSnapshot
import com.github.asl.sys.sentry.gobind.proxy.USBOpenResult
import java.io.IOException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.withContext

/**
 * In-process Android `UsbManager` session owned by `SentryService` when `dev.asl.usb=true`.
 *
 * Delegates hotplug ordering to [UsbHotplugQueue] and `FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE`
 * lease tracking to [UsbFgsLeaseTracker], keeping Android `UsbManager` / `ParcelFileDescriptor`
 * handling in this thin platform shell.
 */
internal class UsbHostSession private constructor(
    val initialDevices: List<USBDeviceSnapshot>,
    private val manager: UsbManager?,
    private val monitor: UsbDeviceMonitor?,
    private val permissions: UsbPermissionCoordinator?,
    private val hotplugQueue: UsbHotplugQueue,
    private val leaseTracker: UsbFgsLeaseTracker,
) {
    private sealed interface OpenedDevice {
        class Ready(
            val dup: ParcelFileDescriptor,
            val serial: String,
            val rawDescriptors: ByteArray,
        ) : OpenedDevice

        data class Failed(val errno: Int) : OpenedDevice
    }

    fun startObserving(
        scope: CoroutineScope,
        onAttached: suspend (USBDeviceSnapshot) -> Unit,
        onDetached: suspend (Long) -> Unit,
    ) {
        hotplugQueue.startObserving(
            scope = scope,
            dispatcher = Dispatchers.IO,
            onAttached = onAttached,
            onDetached = onDetached,
            onError = { err -> Log.w(TAG, "Dispatching USB hotplug event failed", err) },
        )
    }

    suspend fun openDevice(deviceId: Long, requestPermission: Boolean): USBOpenResult {
        if (leaseTracker.isClosed) return errorResult(OsConstants.ENODEV)
        var pendingDup: ParcelFileDescriptor? = null
        var counted = false
        try {
            val opened = openAndroidDevice(deviceId.toInt(), requestPermission)
            if (opened is OpenedDevice.Failed) {
                return errorResult(opened.errno)
            }
            opened as OpenedDevice.Ready
            pendingDup = opened.dup
            if (!leaseTracker.onFdOpened()) {
                closeQuietly(pendingDup)
                pendingDup = null
                return errorResult(OsConstants.ENODEV)
            }
            counted = true
            val rawFd = opened.dup.detachFd().toLong()
            pendingDup = null
            return USBOpenResult(
                fd = rawFd,
                errno = 0L,
                serial = opened.serial,
                rawDescriptors = opened.rawDescriptors,
            )
        } catch (err: IOException) {
            Log.w(TAG, "USB FD duplication failed for deviceId=$deviceId", err)
            rollbackOpen(pendingDup, counted)
            return errorResult(OsConstants.EIO)
        } catch (err: Throwable) {
            rollbackOpen(pendingDup, counted)
            throw err
        }
    }

    fun releaseLease() = leaseTracker.onFdClosed()

    /**
     * Stops hotplug broadcasts and unblocks any in-flight permission prompt before
     * `Sentry.stop()` tears down the kernel, preventing shutdown stalls on a 60 s dialog.
     */
    fun beginShutdown() = hotplugQueue.beginShutdown(::closeInputs)

    suspend fun close() {
        withContext(NonCancellable) {
            hotplugQueue.close(::closeInputs)
            leaseTracker.close()
        }
    }

    private fun closeInputs() {
        monitor?.close()
        permissions?.close()
    }

    private suspend fun rollbackOpen(dup: ParcelFileDescriptor?, counted: Boolean) {
        withContext(NonCancellable) {
            closeQuietly(dup)
            if (counted) {
                leaseTracker.rollbackOpen()
            }
        }
    }

    private suspend fun openAndroidDevice(
        deviceId: Int,
        requestPermission: Boolean,
    ): OpenedDevice {
        val mgr = manager
        val mon = monitor
        val perms = permissions
        if (mgr == null || mon == null || perms == null) {
            return OpenedDevice.Failed(OsConstants.ENODEV)
        }
        val device = mon.findDevice(deviceId)
            ?: return OpenedDevice.Failed(OsConstants.ENODEV)
        val permitted = if (requestPermission) {
            perms.ensurePermission(device) { mon.findDevice(deviceId) != null }
        } else {
            mgr.hasPermission(device)
        }
        if (!permitted) {
            return OpenedDevice.Failed(OsConstants.EACCES)
        }
        val live = mon.findDevice(deviceId)
            ?: return OpenedDevice.Failed(OsConstants.ENODEV)

        var dup: ParcelFileDescriptor? = null
        try {
            var rawDescriptors = ByteArray(0)
            var serial = ""
            withContext(Dispatchers.IO) {
                val conn = mgr.openDevice(live) ?: return@withContext
                try {
                    rawDescriptors = conn.rawDescriptors ?: ByteArray(0)
                    serial = UsbDeviceMapper.safeSerialNumber(live)
                    val rawFd = conn.fileDescriptor
                    if (rawFd >= 0) {
                        dup = ParcelFileDescriptor.fromFd(rawFd)
                    }
                } finally {
                    conn.close()
                }
            }
            val owned = dup ?: return OpenedDevice.Failed(OsConstants.EIO)
            return OpenedDevice.Ready(
                dup = owned,
                serial = serial,
                rawDescriptors = rawDescriptors,
            )
        } catch (err: Throwable) {
            closeQuietly(dup)
            if (err is IOException) {
                Log.w(TAG, "ParcelFileDescriptor.fromFd failed for deviceId=$deviceId", err)
                return OpenedDevice.Failed(OsConstants.EIO)
            }
            throw err
        }
    }

    companion object {
        private const val TAG = "AslSentryUsb"

        private fun closeQuietly(pfd: ParcelFileDescriptor?) {
            if (pfd != null) {
                runCatching { pfd.close() }.onFailure {}
            }
        }

        fun errorResult(errno: Int): USBOpenResult = USBOpenResult(
            fd = -1L,
            errno = errno.toLong(),
            serial = "",
            rawDescriptors = ByteArray(0),
        )

        suspend fun open(
            context: Context,
            parentScope: CoroutineScope,
            acquireForegroundService: suspend (Int, (() -> Unit)?) -> ForegroundLease?,
        ): UsbHostSession {
            val appContext = context.applicationContext
            val manager = appContext.getSystemService(Context.USB_SERVICE) as? UsbManager
            if (manager == null) {
                Log.w(TAG, "Android UsbManager system service unavailable; running empty")
            }
            val hotplugQueue = UsbHotplugQueue()
            val permissions = manager?.let { UsbPermissionCoordinator.create(appContext, it) }
            val monitor = manager?.let { mgr ->
                UsbDeviceMonitor(
                    context = appContext,
                    manager = mgr,
                    onAttached = { snap -> hotplugQueue.enqueueAttached(snap) },
                    onDetached = { devId ->
                        permissions?.onDeviceDetached(devId)
                        hotplugQueue.enqueueDetached(devId.toUInt().toLong())
                    },
                )
            }
            val initial = try {
                if (monitor != null) {
                    withContext(Dispatchers.IO) { monitor.start() }
                } else {
                    emptyList()
                }
            } catch (error: Throwable) {
                hotplugQueue.close {
                    monitor?.close()
                    permissions?.close()
                }
                throw error
            }
            val leaseTracker = UsbFgsLeaseTracker(
                parentScope = parentScope,
                acquireLease = { onRevoked ->
                    acquireForegroundService(
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
                        onRevoked,
                    )
                },
                onLeaseUnavailable = {
                    Log.w(TAG, "connectedDevice FGS lease unavailable; continuing with USB grant")
                },
            )
            return UsbHostSession(
                initialDevices = initial,
                manager = manager,
                monitor = monitor,
                permissions = permissions,
                hotplugQueue = hotplugQueue,
                leaseTracker = leaseTracker,
            )
        }
    }
}
