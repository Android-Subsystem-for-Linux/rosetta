package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.os.ParcelUuid
import android.util.Log
import androidx.core.content.ContextCompat
import com.github.asl.sys.bluetooth.bindings.NativeAdapterInfo
import com.github.asl.sys.bluetooth.bindings.NativeBondedDevice
import com.github.asl.sys.bluetooth.bindings.NativeDeviceFound
import java.io.ByteArrayOutputStream
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Observes Android's public [BluetoothAdapter] broadcasts (power state, scan mode, Classic
 * discovery, bonding, and SDP UUIDs) and produces normalized snapshots for `libasl.bluetooth.so`.
 */
internal class AdapterMonitor(
    private val context: Context,
    private val onAdapterChanged: (NativeAdapterInfo) -> Unit,
    private val onDeviceFound: (NativeDeviceFound) -> Unit,
    private val onBondChanged: (address: String, addressType: UByte, bonded: Boolean) -> Unit,
) {
    private val bluetoothManager: BluetoothManager? =
        context.getSystemService(BluetoothManager::class.java)
    private val pendingUuids = ConcurrentHashMap<String, CompletableDeferred<List<String>>>()

    @Volatile
    private var registered = false

    private val systemReceiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, intent: Intent) {
            when (intent.action) {
                BluetoothAdapter.ACTION_STATE_CHANGED,
                BluetoothAdapter.ACTION_SCAN_MODE_CHANGED,
                BluetoothAdapter.ACTION_DISCOVERY_STARTED,
                BluetoothAdapter.ACTION_DISCOVERY_FINISHED,
                -> emitAdapterSnapshot()

                BluetoothDevice.ACTION_FOUND -> handleClassicDeviceFound(intent)

                BluetoothDevice.ACTION_BOND_STATE_CHANGED -> handleBondChanged(intent)

                BluetoothDevice.ACTION_UUID -> handleUuidBroadcast(intent)
            }
        }
    }

    val adapter: BluetoothAdapter?
        get() = bluetoothManager?.adapter

    val manager: BluetoothManager?
        get() = bluetoothManager

    fun start() {
        if (registered) return
        val systemFilter = IntentFilter().apply {
            addAction(BluetoothAdapter.ACTION_STATE_CHANGED)
            addAction(BluetoothAdapter.ACTION_SCAN_MODE_CHANGED)
            addAction(BluetoothAdapter.ACTION_DISCOVERY_STARTED)
            addAction(BluetoothAdapter.ACTION_DISCOVERY_FINISHED)
            addAction(BluetoothDevice.ACTION_FOUND)
            addAction(BluetoothDevice.ACTION_BOND_STATE_CHANGED)
            addAction(BluetoothDevice.ACTION_UUID)
        }
        ContextCompat.registerReceiver(
            context,
            systemReceiver,
            systemFilter,
            ContextCompat.RECEIVER_EXPORTED,
        )
        registered = true
    }

    fun close() {
        if (!registered) return
        registered = false
        runCatching { context.unregisterReceiver(systemReceiver) }.onFailure {}
        pendingUuids.values.forEach { it.cancel() }
        pendingUuids.clear()
    }

    fun emitAdapterSnapshot() {
        onAdapterChanged(snapshot())
    }

    @SuppressLint("MissingPermission") // Guarded explicitly via BluetoothPermissions checks below.
    fun snapshot(): NativeAdapterInfo {
        val bt = adapter
        val hasConnect = BluetoothPermissions.hasConnectPermission(context)
        val hasScan = BluetoothPermissions.hasScanPermission(context)
        val leSupported =
            context.packageManager.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE)
        val address = resolveLocalAddress(bt, hasConnect)

        if (bt == null) {
            return NativeAdapterInfo(
                address = address,
                name = DEFAULT_ADAPTER_NAME,
                available = false,
                powered = false,
                permissionGranted = hasConnect && hasScan,
                leSupported = leSupported,
                lePeripheralSupported = false,
                discovering = false,
                discoverable = false,
                classOfDevice = 0u,
                bondedDevices = emptyList(),
            )
        }

        val powered = runCatching { bt.isEnabled }.getOrDefault(false)
        val peripheralSupported =
            powered && runCatching { bt.isMultipleAdvertisementSupported }.getOrDefault(false)
        if (!hasConnect) {
            return NativeAdapterInfo(
                address = address,
                name = DEFAULT_ADAPTER_NAME,
                available = true,
                powered = powered,
                permissionGranted = false,
                leSupported = leSupported,
                lePeripheralSupported = peripheralSupported,
                discovering = false,
                discoverable = false,
                classOfDevice = 0u,
                bondedDevices = emptyList(),
            )
        }

        val adapterName =
            runCatching { bt.name }.getOrNull().orEmpty().ifBlank { DEFAULT_ADAPTER_NAME }
        val discovering = hasScan && runCatching { bt.isDiscovering }.getOrDefault(false)
        val scanMode = runCatching { bt.scanMode }.getOrDefault(BluetoothAdapter.SCAN_MODE_NONE)
        val bonded = runCatching { bt.bondedDevices.orEmpty() }
            .getOrDefault(emptySet())
            .map(::buildBondedDevice)

        return NativeAdapterInfo(
            address = address,
            name = adapterName,
            available = true,
            powered = powered,
            permissionGranted = hasScan,
            leSupported = leSupported,
            lePeripheralSupported = peripheralSupported,
            discovering = discovering,
            discoverable = scanMode == BluetoothAdapter.SCAN_MODE_CONNECTABLE_DISCOVERABLE,
            classOfDevice = 0u,
            bondedDevices = bonded,
        )
    }

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    fun createBond(address: String): Boolean {
        if (!BluetoothPermissions.hasConnectPermission(context)) return false
        val bt = adapter ?: return false
        val device = runCatching { bt.getRemoteDevice(address.uppercase(Locale.US)) }.getOrNull()
            ?: return false
        return runCatching { device.createBond() }.getOrDefault(false)
    }

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    suspend fun fetchUuids(address: String): List<String> {
        if (!BluetoothPermissions.hasConnectPermission(context)) return emptyList()
        val bt = adapter ?: return emptyList()
        val norm = address.uppercase(Locale.US)
        val device = runCatching { bt.getRemoteDevice(norm) }.getOrNull() ?: return emptyList()

        val cached = runCatching { device.uuids?.map { it.uuid.toString() }.orEmpty() }
            .getOrDefault(emptyList())
        if (cached.isNotEmpty()) return cached

        val waiter = CompletableDeferred<List<String>>()
        pendingUuids[norm] = waiter
        return try {
            if (runCatching { device.fetchUuidsWithSdp() }.getOrDefault(false)) {
                withTimeoutOrNull(SDP_FETCH_TIMEOUT_MS) { waiter.await() }.orEmpty()
            } else {
                emptyList()
            }
        } finally {
            pendingUuids.remove(norm, waiter)
        }
    }

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    private fun handleClassicDeviceFound(intent: Intent) {
        val device = extraDevice(intent) ?: return
        val rssi = intent.getShortExtra(BluetoothDevice.EXTRA_RSSI, DEFAULT_RSSI.toShort()).toInt()
        val name = if (BluetoothPermissions.hasConnectPermission(context)) {
            runCatching { device.name }.getOrNull().orEmpty()
        } else {
            ""
        }
        onDeviceFound(
            NativeDeviceFound(
                address = device.address.uppercase(Locale.US),
                addressType = ADDR_TYPE_BREDR,
                rssi = rssi,
                flags = 0u,
                eirData = encodeNameEir(name),
                connectable = true,
            ),
        )
    }

    private fun handleBondChanged(intent: Intent) {
        val device = extraDevice(intent) ?: return
        val state = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.BOND_NONE)
        if (state != BluetoothDevice.BOND_BONDED && state != BluetoothDevice.BOND_NONE) return
        onBondChanged(
            device.address.uppercase(Locale.US),
            resolveAddressType(device),
            state == BluetoothDevice.BOND_BONDED,
        )
    }

    private fun handleUuidBroadcast(intent: Intent) {
        val device = extraDevice(intent) ?: return
        val parcelables =
            parcelableArrayExtra(intent, BluetoothDevice.EXTRA_UUID, ParcelUuid::class.java)
        pendingUuids[device.address.uppercase(Locale.US)]
            ?.complete(parcelables.map { it.uuid.toString() })
    }

    private fun extraDevice(intent: Intent): BluetoothDevice? =
        parcelableExtra(intent, BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)

    @SuppressLint("MissingPermission") // Caller verified BLUETOOTH_CONNECT.
    private fun buildBondedDevice(device: BluetoothDevice): NativeBondedDevice = NativeBondedDevice(
        address = device.address.uppercase(Locale.US),
        addressType = resolveAddressType(device),
        name = runCatching { device.name }.getOrNull().orEmpty(),
        classOfDevice = (runCatching { device.bluetoothClass?.deviceClass }.getOrNull() ?: 0)
            .toUInt(),
        uuids = runCatching { device.uuids?.map { it.uuid.toString() }.orEmpty() }
            .getOrDefault(emptyList()),
    )

    @SuppressLint("MissingPermission", "HardwareIds") // Fallback synthesizes valid local MAC.
    private fun resolveLocalAddress(bt: BluetoothAdapter?, hasConnect: Boolean): String {
        if (bt != null && hasConnect) {
            val raw = runCatching { bt.address }.getOrNull().orEmpty().uppercase(Locale.US)
            if (raw.isNotEmpty() && raw != ANDROID_PLACEHOLDER_ADDR && raw != ZERO_ADDR) {
                return raw
            }
        }
        return SYNTHETIC_LOCAL_ADDR
    }

    companion object {
        const val ADDR_TYPE_BREDR: UByte = 0u
        const val ADDR_TYPE_LE_PUBLIC: UByte = 1u
        const val ADDR_TYPE_LE_RANDOM: UByte = 2u

        private const val DEFAULT_ADAPTER_NAME = "ASL Virtual Bluetooth"
        private const val ANDROID_PLACEHOLDER_ADDR = "02:00:00:00:00:00"
        private const val ZERO_ADDR = "00:00:00:00:00:00"
        private const val SYNTHETIC_LOCAL_ADDR = "02:41:53:4C:00:01"
        private const val DEFAULT_RSSI = -60
        private const val SDP_FETCH_TIMEOUT_MS = 10_000L

        @SuppressLint("MissingPermission") // Only inspects non-privileged type metadata.
        fun resolveAddressType(device: BluetoothDevice): UByte {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) {
                return when (device.addressType) {
                    BluetoothDevice.ADDRESS_TYPE_PUBLIC -> ADDR_TYPE_LE_PUBLIC
                    BluetoothDevice.ADDRESS_TYPE_RANDOM -> ADDR_TYPE_LE_RANDOM
                    else -> ADDR_TYPE_LE_PUBLIC
                }
            }
            return when (runCatching { device.type }.getOrDefault(BluetoothDevice.DEVICE_TYPE_LE)) {
                BluetoothDevice.DEVICE_TYPE_CLASSIC -> ADDR_TYPE_BREDR
                else -> ADDR_TYPE_LE_PUBLIC
            }
        }

        fun encodeNameEir(name: String): ByteArray {
            if (name.isEmpty()) return ByteArray(0)
            val bytes = name.toByteArray(Charsets.UTF_8)
            val len = minOf(bytes.size, 240)
            val out = ByteArrayOutputStream(len + 2)
            out.write(len + 1)
            out.write(0x09)
            out.write(bytes, 0, len)
            return out.toByteArray()
        }

        // Fallback required for API 29-32 before getParcelableExtra(Class).
        @Suppress("DEPRECATION")
        private fun <T> parcelableExtra(intent: Intent, key: String, clazz: Class<T>): T? =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableExtra(key, clazz)
            } else {
                clazz.cast(intent.getParcelableExtra(key))
            }

        // Fallback required for API 29-32 before getParcelableArrayExtra(Class).
        @Suppress("DEPRECATION")
        private fun <T> parcelableArrayExtra(
            intent: Intent,
            key: String,
            clazz: Class<T>,
        ): List<T> {
            val arr = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableArrayExtra(key, clazz)
            } else {
                intent.getParcelableArrayExtra(key)
            } ?: return emptyList()
            return arr.mapNotNull { item ->
                if (clazz.isInstance(item)) {
                    clazz.cast(item)
                } else {
                    Log.w(BluetoothTrade.TAG, "Ignoring unexpected parcelable $item for $key")
                    null
                }
            }
        }
    }
}
