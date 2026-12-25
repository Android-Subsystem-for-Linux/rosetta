package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.os.SystemClock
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
    private val clockMs: () -> Long = SystemClock::elapsedRealtime,
    private val onDeviceFound: (sessionId: String, device: NativeDeviceFound) -> Unit,
    private val onDiscoveryChanged: (
        sessionId: String,
        discovering: Boolean,
        transportMask: Int,
    ) -> Unit,
) {
    interface Driver {
        fun startLeScan(
            onResult: (NativeDeviceFound) -> Unit,
            onFailed: (errorCode: Int) -> Unit,
        ): Boolean

        fun stopLeScan()

        fun startClassicDiscovery(): Boolean

        fun cancelClassicDiscovery()
    }

    private data class DeviceKey(val address: String, val addressType: UByte)

    private data class CachedDevice(val event: NativeDeviceFound, val seenAtMs: Long)

    private val lock = Any()
    private val leases = LinkedHashMap<String, Int>()
    private val startTimestamps = ArrayDeque<Long>()
    private val recentDevices = LinkedHashMap<DeviceKey, CachedDevice>()
    private var leScanActive = false
    private var leScanGeneration = 0L
    private var classicActive = false

    fun setDiscovery(sessionId: String, enabled: Boolean, transportMask: Int): Boolean {
        val replay: List<NativeDeviceFound>
        val notifyChange: Triple<String, Boolean, Int>?
        synchronized(lock) {
            val effectiveMask = if (transportMask == 0) MASK_LE_ALL else transportMask
            if (enabled) {
                val previous = leases.put(sessionId, effectiveMask)
                if (!reconcileLocked()) {
                    if (previous != null) {
                        leases[sessionId] = previous
                    } else {
                        leases.remove(sessionId)
                    }
                    reconcileLocked()
                    return false
                }
                val now = clockMs()
                pruneCacheLocked(now)
                replay = recentDevices.values
                    .map { it.event }
                    .filter { matchesTransportMask(it.addressType, effectiveMask) }
                notifyChange = Triple(sessionId, true, effectiveMask)
            } else {
                val removed = leases.remove(sessionId)
                reconcileLocked()
                replay = emptyList()
                notifyChange = removed?.let { Triple(sessionId, false, it) }
            }
        }
        replay.forEach { dev -> onDeviceFound(sessionId, dev) }
        notifyChange?.let { (sid, active, mask) -> onDiscoveryChanged(sid, active, mask) }
        return true
    }

    fun onClassicDeviceFound(device: NativeDeviceFound) {
        handleScannedDevice(device)
    }

    fun onClassicDiscoveryFinished() {
        val stopped = ArrayList<Pair<String, Int>>()
        synchronized(lock) {
            if (!classicActive) return
            classicActive = false
            val it = leases.entries.iterator()
            while (it.hasNext()) {
                val entry = it.next()
                val oldMask = entry.value
                if (oldMask and MASK_BREDR == 0) continue
                val remaining = oldMask and MASK_BREDR.inv()
                if (remaining == 0) {
                    stopped.add(entry.key to oldMask)
                    it.remove()
                } else {
                    entry.setValue(remaining)
                }
            }
        }
        stopped.forEach { (sid, mask) -> onDiscoveryChanged(sid, false, mask) }
    }

    fun releaseSession(sessionId: String) {
        val removedMask: Int
        synchronized(lock) {
            removedMask = leases.remove(sessionId) ?: return
            reconcileLocked()
        }
        onDiscoveryChanged(sessionId, false, removedMask)
    }

    fun activeLeaseCount(): Int = synchronized(lock) { leases.size }

    fun close() {
        synchronized(lock) {
            leases.clear()
            leScanGeneration++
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
            val gen = ++leScanGeneration
            val started = driver.startLeScan(
                onResult = ::handleScannedDevice,
                onFailed = { code -> handleLeScanFailed(gen, code) },
            )
            if (!started) {
                return false
            }
            startTimestamps.addLast(now)
            leScanActive = true
        } else if (!wantLe && leScanActive) {
            leScanGeneration++
            driver.stopLeScan()
            leScanActive = false
        }

        if (wantClassic && !classicActive) {
            classicActive = driver.startClassicDiscovery()
            if (!classicActive && !wantLe) {
                return false
            }
        } else if (!wantClassic && classicActive) {
            driver.cancelClassicDiscovery()
            classicActive = false
        }
        return true
    }

    private fun handleLeScanFailed(generation: Long, errorCode: Int) {
        val stopped = ArrayList<Pair<String, Int>>()
        synchronized(lock) {
            if (generation != leScanGeneration || !leScanActive) return
            Log.w(BluetoothService.TAG, "BLE scan failed asynchronously errorCode=$errorCode")
            leScanActive = false
            val it = leases.entries.iterator()
            while (it.hasNext()) {
                val entry = it.next()
                val oldMask = entry.value
                if (oldMask and MASK_LE_ALL == 0) continue
                val remaining = oldMask and MASK_LE_ALL.inv()
                if (remaining == 0) {
                    stopped.add(entry.key to oldMask)
                    it.remove()
                } else {
                    entry.setValue(remaining)
                }
            }
        }
        stopped.forEach { (sid, mask) -> onDiscoveryChanged(sid, false, mask) }
    }

    private fun handleScannedDevice(device: NativeDeviceFound) {
        val recipients: List<String>
        synchronized(lock) {
            val now = clockMs()
            pruneCacheLocked(now)
            val key = DeviceKey(device.address, device.addressType)
            // Remove before re-inserting so LinkedHashMap preserves recency order for LRU eviction.
            recentDevices.remove(key)
            recentDevices[key] = CachedDevice(device, now)
            while (recentDevices.size > MAX_CACHED_DEVICES) {
                val oldestKey = recentDevices.keys.firstOrNull() ?: break
                recentDevices.remove(oldestKey)
            }
            recipients = leases.entries
                .filter { matchesTransportMask(device.addressType, it.value) }
                .map { it.key }
        }
        recipients.forEach { sid -> onDeviceFound(sid, device) }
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
        private val cbLock = Any()
        private var callback: ScanCallback? = null

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasScanPermission.
        override fun startLeScan(
            onResult: (NativeDeviceFound) -> Unit,
            onFailed: (errorCode: Int) -> Unit,
        ): Boolean {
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
                    synchronized(cbLock) {
                        if (callback === this) callback = null
                    }
                    Log.w(BluetoothService.TAG, "BLE scan failed with errorCode=$errorCode")
                    onFailed(errorCode)
                }
            }
            val settings = ScanSettings.Builder()
                .setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY)
                .build()
            synchronized(cbLock) {
                callback = cb
            }
            return try {
                scanner.startScan(null, settings, cb)
                true
            } catch (error: SecurityException) {
                synchronized(cbLock) {
                    if (callback === cb) callback = null
                }
                Log.w(BluetoothService.TAG, "BLE scan denied by Android", error)
                false
            }
        }

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasScanPermission.
        override fun stopLeScan() {
            val cb = synchronized(cbLock) {
                callback.also { callback = null }
            } ?: return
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
        internal const val MAX_CACHED_DEVICES = 128

        private fun matchesTransportMask(addressType: UByte, mask: Int): Boolean =
            when (addressType) {
                AdapterMonitor.ADDR_TYPE_BREDR -> mask and MASK_BREDR != 0
                AdapterMonitor.ADDR_TYPE_LE_PUBLIC -> mask and MASK_LE_PUBLIC != 0
                AdapterMonitor.ADDR_TYPE_LE_RANDOM -> mask and MASK_LE_RANDOM != 0
                else -> mask and MASK_LE_ALL != 0
            }
    }
}
