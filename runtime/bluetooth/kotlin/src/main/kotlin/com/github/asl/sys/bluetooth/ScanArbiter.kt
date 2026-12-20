package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.util.Log
import com.github.asl.sys.bluetooth.bindings.NativeDeviceFound
import java.util.Locale

/**
 * Coalesces concurrent BLE/Classic discovery leases across containers and enforces Android's
 * 5-starts-per-30-seconds BLE scanner rate limit while replaying recently observed devices to
 * newly joining sessions.
 */
internal class ScanArbiter(
    private val driver: Driver,
    private val clockMs: () -> Long = System::currentTimeMillis,
    private val onDeviceFound: (sessionId: String, device: NativeDeviceFound) -> Unit,
    private val onDiscoveryChanged: (discovering: Boolean, transportMask: Int) -> Unit,
) {
    interface Driver {
        fun startLeScan(onResult: (NativeDeviceFound) -> Unit): Boolean

        fun stopLeScan()

        fun startClassicDiscovery(): Boolean

        fun cancelClassicDiscovery()
    }

    private data class CachedDevice(val event: NativeDeviceFound, val seenAtMs: Long)

    private val lock = Any()
    private val leases = LinkedHashMap<String, Int>()
    private val startTimestamps = ArrayDeque<Long>()
    private val recentDevices = LinkedHashMap<String, CachedDevice>()
    private var leScanActive = false
    private var classicActive = false

    fun setDiscovery(sessionId: String, enabled: Boolean, transportMask: Int): Boolean {
        val replay: List<NativeDeviceFound>
        val maskChange: Pair<Boolean, Int>
        synchronized(lock) {
            val effectiveMask = if (transportMask == 0) MASK_LE_ALL else transportMask
            if (enabled) {
                leases[sessionId] = effectiveMask
                if (!reconcileLocked()) {
                    leases.remove(sessionId)
                    return false
                }
                val now = clockMs()
                pruneCacheLocked(now)
                replay = recentDevices.values.map { it.event }
                maskChange = true to combinedMaskLocked()
            } else {
                leases.remove(sessionId)
                reconcileLocked()
                replay = emptyList()
                maskChange = (leases.isNotEmpty()) to combinedMaskLocked()
            }
        }
        replay.forEach { dev -> onDeviceFound(sessionId, dev) }
        val (active, mask) = maskChange
        onDiscoveryChanged(active, mask)
        return true
    }

    fun releaseSession(sessionId: String) {
        val stateAfter: Pair<Boolean, Int>
        synchronized(lock) {
            if (leases.remove(sessionId) == null) return
            reconcileLocked()
            stateAfter = (leases.isNotEmpty()) to combinedMaskLocked()
        }
        val (active, mask) = stateAfter
        onDiscoveryChanged(active, mask)
    }

    fun activeLeaseCount(): Int = synchronized(lock) { leases.size }

    fun close() {
        synchronized(lock) {
            leases.clear()
            if (leScanActive) {
                driver.stopLeScan()
                leScanActive = false
            }
            if (classicActive) {
                driver.cancelClassicDiscovery()
                classicActive = false
            }
            recentDevices.clear()
        }
    }

    private fun reconcileLocked(): Boolean {
        val combined = combinedMaskLocked()
        val wantLe = combined and MASK_LE_ALL != 0
        val wantClassic = combined and MASK_BREDR != 0

        if (wantLe && !leScanActive) {
            val now = clockMs()
            pruneWindowLocked(now)
            if (startTimestamps.size >= MAX_STARTS_PER_WINDOW) {
                return false
            }
            if (!driver.startLeScan(::handleScannedDevice)) {
                return false
            }
            startTimestamps.addLast(now)
            leScanActive = true
        } else if (!wantLe && leScanActive) {
            driver.stopLeScan()
            leScanActive = false
        }

        if (wantClassic && !classicActive) {
            classicActive = driver.startClassicDiscovery()
        } else if (!wantClassic && classicActive) {
            driver.cancelClassicDiscovery()
            classicActive = false
        }
        return true
    }

    private fun handleScannedDevice(device: NativeDeviceFound) {
        val shouldBroadcast: Boolean
        synchronized(lock) {
            val now = clockMs()
            pruneCacheLocked(now)
            recentDevices[device.address] = CachedDevice(device, now)
            if (recentDevices.size > MAX_CACHED_DEVICES) {
                val oldestKey = recentDevices.keys.firstOrNull()
                if (oldestKey != null) recentDevices.remove(oldestKey)
            }
            shouldBroadcast = leases.isNotEmpty()
        }
        if (shouldBroadcast) {
            onDeviceFound("", device)
        }
    }

    private fun combinedMaskLocked(): Int {
        var mask = 0
        for (m in leases.values) {
            mask = mask or m
        }
        return mask
    }

    private fun pruneWindowLocked(nowMs: Long) {
        while (startTimestamps.isNotEmpty() &&
            nowMs - startTimestamps.first() >= RATE_LIMIT_WINDOW_MS
        ) {
            startTimestamps.removeFirst()
        }
    }

    private fun pruneCacheLocked(nowMs: Long) {
        val it = recentDevices.entries.iterator()
        while (it.hasNext()) {
            if (nowMs - it.next().value.seenAtMs > DEVICE_CACHE_TTL_MS) {
                it.remove()
            }
        }
    }

    /** Android [BluetoothAdapter] + [android.bluetooth.le.BluetoothLeScanner] driver. */
    class AndroidDriver(
        private val context: Context,
        private val adapterProvider: () -> BluetoothAdapter?,
    ) : Driver {
        private var callback: ScanCallback? = null

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasScanPermission.
        override fun startLeScan(onResult: (NativeDeviceFound) -> Unit): Boolean {
            if (!BluetoothPermissions.hasScanPermission(context)) return false
            val adapter = adapterProvider() ?: return false
            if (!runCatching { adapter.isEnabled }.getOrDefault(false)) return false
            val scanner = adapter.bluetoothLeScanner ?: return false

            val cb = object : ScanCallback() {
                override fun onScanResult(callbackType: Int, result: ScanResult) {
                    onResult(toDeviceFound(result))
                }

                override fun onBatchScanResults(results: MutableList<ScanResult>) {
                    results.forEach { onResult(toDeviceFound(it)) }
                }

                override fun onScanFailed(errorCode: Int) {
                    Log.w(BluetoothTrade.TAG, "BLE scan failed with errorCode=$errorCode")
                }
            }
            val settings = ScanSettings.Builder()
                .setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY)
                .build()
            return try {
                scanner.startScan(null, settings, cb)
                callback = cb
                true
            } catch (error: SecurityException) {
                Log.w(BluetoothTrade.TAG, "BLE scan denied by Android", error)
                false
            }
        }

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasScanPermission.
        override fun stopLeScan() {
            val cb = callback ?: return
            callback = null
            if (!BluetoothPermissions.hasScanPermission(context)) return
            val scanner = adapterProvider()?.bluetoothLeScanner ?: return
            runCatching { scanner.stopScan(cb) }.onFailure {}
        }

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasScanPermission.
        override fun startClassicDiscovery(): Boolean {
            if (!BluetoothPermissions.hasScanPermission(context)) return false
            val adapter = adapterProvider() ?: return false
            return runCatching { adapter.startDiscovery() }.getOrDefault(false)
        }

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasScanPermission.
        override fun cancelClassicDiscovery() {
            if (!BluetoothPermissions.hasScanPermission(context)) return
            val adapter = adapterProvider() ?: return
            runCatching { adapter.cancelDiscovery() }.onFailure {}
        }

        private fun toDeviceFound(result: ScanResult): NativeDeviceFound = NativeDeviceFound(
            address = result.device.address.uppercase(Locale.US),
            addressType = AdapterMonitor.resolveAddressType(result.device),
            rssi = result.rssi,
            flags = 0u,
            eirData = result.scanRecord?.bytes ?: ByteArray(0),
            connectable = result.isConnectable,
        )
    }

    companion object {
        const val MASK_BREDR = 1 shl 0
        const val MASK_LE_PUBLIC = 1 shl 1
        const val MASK_LE_RANDOM = 1 shl 2
        const val MASK_LE_ALL = MASK_LE_PUBLIC or MASK_LE_RANDOM

        internal const val MAX_STARTS_PER_WINDOW = 5
        internal const val RATE_LIMIT_WINDOW_MS = 30_000L
        internal const val DEVICE_CACHE_TTL_MS = 15_000L
        private const val MAX_CACHED_DEVICES = 128
    }
}
