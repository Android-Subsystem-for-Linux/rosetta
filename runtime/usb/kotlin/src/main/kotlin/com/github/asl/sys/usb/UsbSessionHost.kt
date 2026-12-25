package com.github.asl.sys.usb

import android.content.Context
import android.content.pm.ServiceInfo
import android.hardware.usb.UsbManager
import android.util.Log
import com.github.asl.process.EmployeeEnvironment
import com.github.asl.process.ForegroundLease
import com.github.asl.process.ManagedSessionRole
import com.github.asl.sys.usb.bindings.NativeUsbDeviceSnapshot
import com.github.asl.sys.usb.bindings.NativeUsbFd
import com.github.asl.sys.usb.bindings.NativeUsbOpenResult
import com.github.asl.sys.usb.bindings.NativeUsbSession
import com.github.asl.sys.usb.bindings.UsbException
import com.github.asl.sys.usb.bindings.UsbHost
import java.io.File
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelAndJoin
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext

/**
 * Coordinates one [NativeUsbSession] with [UsbDeviceMonitor], [UsbPermissionCoordinator],
 * leak-safe [NativeUsbFd] duplication, and serialized `FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE`
 * leasing across concurrent container opens and closes.
 */
internal class UsbSessionHost private constructor(
    private val manager: UsbManager?,
    private val environment: EmployeeEnvironment,
    private val permissions: UsbPermissionCoordinator?,
    private val idleFlag: AtomicBoolean,
) : UsbHost,
    ManagedSessionRole.Session {
    private class ActiveFgsLease(val token: Any, val lease: ForegroundLease)

    private data class ActiveCountsState(val connections: Int, val leases: Int)

    private sealed interface PendingHotplug {
        data class Attached(val snapshot: NativeUsbDeviceSnapshot) : PendingHotplug

        data class Detached(val deviceId: UInt) : PendingHotplug
    }

    private val scope = CoroutineScope(
        environment.scope.coroutineContext + SupervisorJob(environment.scope.coroutineContext.job),
    )
    private val lifecycleMutex = Mutex()
    private val eventLock = Any()
    private var pendingEvents: ArrayDeque<PendingHotplug>? = ArrayDeque()
    private val sessionRef = AtomicReference<NativeUsbSession?>(null)

    @Volatile
    private var monitor: UsbDeviceMonitor? = null

    private val activeCounts = MutableStateFlow(ActiveCountsState(connections = 0, leases = 0))
    private var inFlightOpens = 0
    private var pendingHandoffs = 0
    private var lastActiveLeases = 0
    private var handoffResetJob: Job? = null
    private var fgsLease: ActiveFgsLease? = null
    private var closed = false

    init {
        scope.launch {
            activeCounts.collect { counts ->
                lifecycleMutex.withLock {
                    handleActiveCountsLocked(counts)
                }
            }
        }
    }

    override val isIdle: Boolean
        get() = idleFlag.get()

    private fun attachMonitor(monitor: UsbDeviceMonitor?) {
        this.monitor = monitor
    }

    private fun attachSession(session: NativeUsbSession) {
        val buffered: List<PendingHotplug>
        synchronized(eventLock) {
            sessionRef.set(session)
            buffered = pendingEvents?.toList().orEmpty()
            pendingEvents = null
        }
        for (event in buffered) {
            when (event) {
                is PendingHotplug.Attached -> session.onDeviceAttached(event.snapshot)
                is PendingHotplug.Detached -> session.onDeviceDetached(event.deviceId)
            }
        }
    }

    private fun dispatchAttached(snapshot: NativeUsbDeviceSnapshot) {
        val session = synchronized(eventLock) {
            val s = sessionRef.get()
            if (s == null) {
                pendingEvents?.addLast(PendingHotplug.Attached(snapshot))
            }
            s
        }
        session?.onDeviceAttached(snapshot)
    }

    private fun dispatchDetached(deviceId: Int) {
        val id = deviceId.toUInt()
        val session = synchronized(eventLock) {
            val s = sessionRef.get()
            if (s == null) {
                pendingEvents?.addLast(PendingHotplug.Detached(id))
            }
            s
        }
        session?.onDeviceDetached(id)
    }

    override fun onActiveStateChanged(activeConnections: UInt, activeLeases: UInt) {
        idleFlag.set(activeConnections == 0u && activeLeases == 0u)
        environment.notifyIdleStateChanged()
        activeCounts.value = ActiveCountsState(
            connections = activeConnections.toInt(),
            leases = activeLeases.toInt(),
        )
    }

    private suspend fun handleActiveCountsLocked(counts: ActiveCountsState) {
        if (closed) return
        lastActiveLeases = counts.leases
        if (counts.leases > 0) {
            pendingHandoffs = 0
            handoffResetJob?.cancel()
            handoffResetJob = null
            ensureConnectedDeviceFgsLeaseLocked()
            return
        }
        if (counts.connections == 0) {
            pendingHandoffs = 0
            handoffResetJob?.cancel()
            handoffResetJob = null
        }
        if (inFlightOpens == 0 && pendingHandoffs == 0) {
            releaseFgsLeaseLocked()
        }
    }

    private fun scheduleHandoffExpiryLocked() {
        handoffResetJob?.cancel()
        handoffResetJob = scope.launch {
            delay(HANDOFF_GRACE_TIMEOUT)
            lifecycleMutex.withLock {
                if (pendingHandoffs > 0 && lastActiveLeases == 0) {
                    pendingHandoffs = 0
                    if (inFlightOpens == 0) {
                        releaseFgsLeaseLocked()
                    }
                }
            }
        }
    }

    override suspend fun openDevice(
        deviceId: UInt,
        requestPermission: Boolean,
    ): NativeUsbOpenResult {
        val mgr = manager ?: throw UsbException.NoDevice("Android UsbManager unavailable")
        val mon = monitor ?: throw UsbException.NoDevice("USB device monitor unavailable")
        val perms =
            permissions ?: throw UsbException.NoDevice("USB permission coordinator unavailable")
        val id = deviceId.toInt()
        lifecycleMutex.withLock {
            if (closed) throw UsbException.NoDevice("usb host closed")
            inFlightOpens++
        }
        var handedOff = false
        try {
            val device = mon.findDevice(id)
                ?: throw UsbException.NoDevice("usb device $id not attached")
            val permitted = if (requestPermission) {
                perms.ensurePermission(device)
            } else {
                mgr.hasPermission(device)
            }
            if (!permitted) {
                throw UsbException.PermissionDenied("USB permission denied for device $id")
            }

            // Re-fetch live device after awaiting user consent in case it detached while prompting.
            val live = mon.findDevice(id)
                ?: throw UsbException.NoDevice("usb device $id detached before open")

            val openResult = withContext(Dispatchers.IO) {
                val conn = mgr.openDevice(live)
                    ?: throw UsbException.Io("UsbManager.openDevice returned null for device $id")
                try {
                    val nativeFd = NativeUsbFd.fromRawFd(conn.fileDescriptor)
                    val rawDescriptors = conn.rawDescriptors ?: ByteArray(0)
                    val serial = UsbDeviceMapper.safeSerialNumber(live)
                    NativeUsbOpenResult(
                        fd = nativeFd,
                        rawDescriptors = rawDescriptors,
                        serial = serial,
                    )
                } finally {
                    conn.close()
                }
            }

            lifecycleMutex.withLock {
                if (closed) {
                    throw UsbException.NoDevice("usb host closed during open")
                }
                ensureConnectedDeviceFgsLeaseLocked()
                pendingHandoffs++
                scheduleHandoffExpiryLocked()
                handedOff = true
            }
            return openResult
        } catch (cancel: CancellationException) {
            throw cancel
        } finally {
            withContext(NonCancellable) {
                lifecycleMutex.withLock {
                    inFlightOpens = (inFlightOpens - 1).coerceAtLeast(0)
                    if (!handedOff && lastActiveLeases == 0 && inFlightOpens == 0 &&
                        pendingHandoffs == 0
                    ) {
                        releaseFgsLeaseLocked()
                    }
                }
            }
        }
    }

    private suspend fun ensureConnectedDeviceFgsLeaseLocked() {
        if (fgsLease != null) return
        val token = Any()
        val revoked = AtomicBoolean(false)
        val lease = environment.acquireForegroundService(
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
            onRevoked = {
                revoked.set(true)
                scope.launch {
                    lifecycleMutex.withLock {
                        if (fgsLease?.token === token) {
                            fgsLease = null
                        }
                    }
                }
            },
        )
        if (lease == null) {
            Log.w(UsbRole.TAG, "connectedDevice FGS lease unavailable; continuing with USB grant")
            return
        }
        if (revoked.get()) {
            lease.release()
            return
        }
        fgsLease = ActiveFgsLease(token, lease)
    }

    private suspend fun releaseFgsLeaseLocked() = withContext(NonCancellable) {
        val active = fgsLease ?: return@withContext
        fgsLease = null
        active.lease.release()
    }

    override suspend fun close() {
        withContext(NonCancellable) {
            monitor?.close()
            permissions?.close()
            val session = synchronized(eventLock) {
                pendingEvents = null
                sessionRef.getAndSet(null)
            }
            lifecycleMutex.withLock {
                closed = true
                pendingHandoffs = 0
                handoffResetJob?.cancel()
                handoffResetJob = null
                releaseFgsLeaseLocked()
            }
            session?.shutdown()
            scope.coroutineContext.job.cancelAndJoin()
            session?.close()
        }
    }

    companion object {
        private val HANDOFF_GRACE_TIMEOUT = 2.seconds

        suspend fun open(socketFile: File, environment: EmployeeEnvironment): UsbSessionHost {
            val appContext = environment.context.applicationContext
            val manager = appContext.getSystemService(Context.USB_SERVICE) as? UsbManager
            if (manager == null) {
                Log.w(UsbRole.TAG, "Android UsbManager system service unavailable; running empty")
            }
            val permissions = manager?.let { UsbPermissionCoordinator.create(appContext, it) }
            val host = UsbSessionHost(
                manager = manager,
                environment = environment,
                permissions = permissions,
                idleFlag = AtomicBoolean(true),
            )
            val monitor = manager?.let { mgr ->
                UsbDeviceMonitor(
                    context = appContext,
                    manager = mgr,
                    onAttached = { snap -> host.dispatchAttached(snap) },
                    onDetached = { devId ->
                        permissions?.onDeviceDetached(devId)
                        host.dispatchDetached(devId)
                    },
                )
            }
            host.attachMonitor(monitor)
            val initial = try {
                if (monitor != null) {
                    withContext(Dispatchers.IO) { monitor.start() }
                } else {
                    emptyList()
                }
            } catch (error: Throwable) {
                monitor?.close()
                permissions?.close()
                throw error
            }
            val session = try {
                NativeUsbSession.open(
                    socketPath = socketFile.absolutePath,
                    initialDevices = initial,
                    host = host,
                )
            } catch (error: Throwable) {
                monitor?.close()
                permissions?.close()
                throw error
            }
            return try {
                currentCoroutineContext().ensureActive()
                host.attachSession(session)
                host
            } catch (error: Throwable) {
                withContext(NonCancellable) {
                    monitor?.close()
                    permissions?.close()
                    session.shutdown()
                    session.close()
                }
                throw error
            }
        }
    }
}
