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
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * In-process Android `UsbManager` session owned by `SentryService` when `dev.asl.usb=true`.
 *
 * Bridges initial/hotplug device snapshots into Go Sentry over an ordered [Channel], duplicates
 * kernel `usbdevfs` FDs via `ParcelFileDescriptor.fromFd` (`F_DUPFD_CLOEXEC`) with immediate
 * `UsbDeviceConnection` release, and manages `FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE` leases
 * directly from exact in-process open-FD counts.
 */
internal class UsbHostSession internal constructor(
    val initialDevices: List<USBDeviceSnapshot>,
    parentScope: CoroutineScope,
    private val events: Channel<HotplugEvent>,
    private val ioDispatcher: CoroutineDispatcher,
    private val acquireFgsLease: suspend (onRevoked: () -> Unit) -> ForegroundLease?,
    private val opener: suspend (deviceId: Int, requestPermission: Boolean) -> OpenedDevice,
    private val shutdownInputs: () -> Unit,
) {
    internal sealed interface HotplugEvent {
        data class Attached(val snapshot: USBDeviceSnapshot) : HotplugEvent

        data class Detached(val deviceId: Long) : HotplugEvent
    }

    internal sealed interface OpenedDevice {
        class Ready(
            val dup: AutoCloseable,
            val detachFd: () -> Int,
            val serial: String,
            val rawDescriptors: ByteArray,
        ) : OpenedDevice

        data class Failed(val errno: Int) : OpenedDevice
    }

    private class ActiveFgsLease(val token: Any, val lease: ForegroundLease)

    private val sessionScope = CoroutineScope(
        parentScope.coroutineContext + SupervisorJob(parentScope.coroutineContext.job),
    )
    private val fgsMutex = Mutex()
    private val activeOpenFds = AtomicInteger(0)
    private val inputsShutDown = AtomicBoolean(false)
    private val observeLock = Any()
    private var observeStarted = false
    private var observeJob: Job? = null
    private var fgsLease: ActiveFgsLease? = null

    @Volatile
    private var closed = false

    fun startObserving(
        scope: CoroutineScope,
        onAttached: suspend (USBDeviceSnapshot) -> Unit,
        onDetached: suspend (Long) -> Unit,
    ) {
        synchronized(observeLock) {
            if (closed || observeStarted) return
            observeStarted = true
            observeJob = scope.launch(ioDispatcher) {
                for (event in events) {
                    try {
                        when (event) {
                            is HotplugEvent.Attached -> onAttached(event.snapshot)
                            is HotplugEvent.Detached -> onDetached(event.deviceId)
                        }
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (err: Throwable) {
                        Log.w(TAG, "Dispatching USB hotplug event failed", err)
                    }
                }
            }
        }
    }

    suspend fun openDevice(deviceId: Long, requestPermission: Boolean): USBOpenResult {
        if (closed) return errorResult(OsConstants.ENODEV)
        var pendingDup: AutoCloseable? = null
        var counted = false
        try {
            val opened = opener(deviceId.toInt(), requestPermission)
            if (opened is OpenedDevice.Failed) {
                return errorResult(opened.errno)
            }
            opened as OpenedDevice.Ready
            pendingDup = opened.dup
            activeOpenFds.incrementAndGet()
            counted = true
            syncFgsLease()
            if (closed) {
                rollbackOpen(pendingDup, counted = true)
                pendingDup = null
                counted = false
                return errorResult(OsConstants.ENODEV)
            }
            val rawFd = opened.detachFd().toLong()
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
        } catch (cancel: CancellationException) {
            rollbackOpen(pendingDup, counted)
            throw cancel
        } catch (err: Throwable) {
            rollbackOpen(pendingDup, counted)
            throw err
        }
    }

    fun releaseLease() {
        val remaining = activeOpenFds.updateAndGet { current ->
            if (current > 0) current - 1 else 0
        }
        if (remaining == 0 && !closed) {
            sessionScope.launch { syncFgsLease() }
        }
    }

    /**
     * Stops hotplug broadcasts and unblocks any in-flight permission prompt before
     * `Sentry.stop()` tears down the kernel, preventing shutdown stalls on a 60 s dialog.
     */
    fun beginShutdown() {
        if (inputsShutDown.compareAndSet(false, true)) {
            shutdownInputs()
        }
    }

    suspend fun close() {
        withContext(NonCancellable) {
            beginShutdown()
            val job = synchronized(observeLock) {
                closed = true
                observeJob.also { observeJob = null }
            }
            events.close()
            job?.cancel()
            fgsMutex.withLock {
                closed = true
                releaseFgsLeaseLocked()
            }
            sessionScope.coroutineContext.job.cancelAndJoin()
        }
    }

    private suspend fun rollbackOpen(dup: AutoCloseable?, counted: Boolean) {
        withContext(NonCancellable) {
            if (dup != null) {
                runCatching { dup.close() }.onFailure {}
            }
            if (counted) {
                activeOpenFds.updateAndGet { current ->
                    if (current > 0) current - 1 else 0
                }
                syncFgsLease()
            }
        }
    }

    private suspend fun syncFgsLease() {
        fgsMutex.withLock {
            val want = !closed && activeOpenFds.get() > 0
            if (want) {
                if (fgsLease != null) return@withLock
                val token = Any()
                val revoked = AtomicBoolean(false)
                val lease = acquireFgsLease {
                    revoked.set(true)
                    sessionScope.launch {
                        fgsMutex.withLock {
                            if (fgsLease?.token === token) {
                                fgsLease = null
                            }
                        }
                    }
                }
                if (lease == null) {
                    Log.w(TAG, "connectedDevice FGS lease unavailable; continuing with USB grant")
                    return@withLock
                }
                if (closed || activeOpenFds.get() == 0 || revoked.get()) {
                    withContext(NonCancellable) { lease.release() }
                    return@withLock
                }
                fgsLease = ActiveFgsLease(token, lease)
            } else {
                releaseFgsLeaseLocked()
            }
        }
    }

    private suspend fun releaseFgsLeaseLocked() = withContext(NonCancellable) {
        val active = fgsLease ?: return@withContext
        fgsLease = null
        active.lease.release()
    }

    companion object {
        private const val TAG = "AslSentryUsb"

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
            val events = Channel<HotplugEvent>(Channel.UNLIMITED)
            val permissions = manager?.let { UsbPermissionCoordinator.create(appContext, it) }
            val monitor = manager?.let { mgr ->
                UsbDeviceMonitor(
                    context = appContext,
                    manager = mgr,
                    onAttached = { snap -> events.trySend(HotplugEvent.Attached(snap)) },
                    onDetached = { devId ->
                        permissions?.onDeviceDetached(devId)
                        events.trySend(HotplugEvent.Detached(devId.toUInt().toLong()))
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
                monitor?.close()
                permissions?.close()
                events.close()
                throw error
            }
            return UsbHostSession(
                initialDevices = initial,
                parentScope = parentScope,
                events = events,
                ioDispatcher = Dispatchers.IO,
                acquireFgsLease = { onRevoked ->
                    acquireForegroundService(
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
                        onRevoked,
                    )
                },
                opener = { deviceId, requestPermission ->
                    openAndroidDevice(manager, monitor, permissions, deviceId, requestPermission)
                },
                shutdownInputs = {
                    monitor?.close()
                    permissions?.close()
                },
            )
        }

        private suspend fun openAndroidDevice(
            manager: UsbManager?,
            monitor: UsbDeviceMonitor?,
            permissions: UsbPermissionCoordinator?,
            deviceId: Int,
            requestPermission: Boolean,
        ): OpenedDevice {
            if (manager == null || monitor == null || permissions == null) {
                return OpenedDevice.Failed(OsConstants.ENODEV)
            }
            val device = monitor.findDevice(deviceId)
                ?: return OpenedDevice.Failed(OsConstants.ENODEV)
            val permitted = if (requestPermission) {
                permissions.ensurePermission(device) { monitor.findDevice(deviceId) != null }
            } else {
                manager.hasPermission(device)
            }
            if (!permitted) {
                return OpenedDevice.Failed(OsConstants.EACCES)
            }
            val live = monitor.findDevice(deviceId)
                ?: return OpenedDevice.Failed(OsConstants.ENODEV)

            var dup: ParcelFileDescriptor? = null
            try {
                var rawDescriptors = ByteArray(0)
                var serial = ""
                withContext(Dispatchers.IO) {
                    val conn = manager.openDevice(live) ?: return@withContext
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
                    detachFd = owned::detachFd,
                    serial = serial,
                    rawDescriptors = rawDescriptors,
                )
            } catch (err: Throwable) {
                runCatching { dup?.close() }.onFailure {}
                if (err is IOException) {
                    Log.w(TAG, "ParcelFileDescriptor.fromFd failed for deviceId=$deviceId", err)
                    return OpenedDevice.Failed(OsConstants.EIO)
                }
                throw err
            }
        }
    }
}
