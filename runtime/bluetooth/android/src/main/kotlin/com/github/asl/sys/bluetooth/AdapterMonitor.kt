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
import com.github.asl.proto.bluetooth.AdapterInfo
import com.github.asl.proto.bluetooth.AddressType
import com.github.asl.proto.bluetooth.BondStateChanged
import com.github.asl.proto.bluetooth.BondedDevice
import com.github.asl.proto.bluetooth.DeviceFound
import com.github.asl.proto.bluetooth.HostEvent
import com.github.asl.proto.bluetooth.UuidList
import com.google.protobuf.ByteString
import java.io.ByteArrayOutputStream
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.withTimeoutOrNull

/**
 * Observes Android's public [BluetoothAdapter] broadcasts (power state, scan mode, Classic
 * discovery, bonding, SDP UUIDs, and app-local permission refreshes) and produces normalized
 * snapshots for virtual container controllers.
 */
internal class AdapterMonitor(
    private val context: Context,
    private val onEvent: (HostEvent) -> Unit,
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

    private val permissionReceiver = object : BroadcastReceiver() {
        override fun onReceive(ctx: Context, intent: Intent) {
            if (intent.action == BluetoothPermissions.ACTION_PERMISSIONS_UPDATED) {
                emitAdapterSnapshot()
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
        ContextCompat.registerReceiver(
            context,
            permissionReceiver,
            IntentFilter(BluetoothPermissions.ACTION_PERMISSIONS_UPDATED),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        registered = true
    }

    fun close() {
        if (!registered) return
        registered = false
        runCatching { context.unregisterReceiver(systemReceiver) }.onFailure {}
        runCatching { context.unregisterReceiver(permissionReceiver) }.onFailure {}
        pendingUuids.values.forEach { it.cancel() }
        pendingUuids.clear()
    }

    @SuppressLint("MissingPermission") // Guarded explicitly via BluetoothPermissions checks below.
    fun snapshot(): AdapterInfo {
        val bt = adapter
        val hasConnect = BluetoothPermissions.hasConnectPermission(context)
        val hasScan = BluetoothPermissions.hasScanPermission(context)
        val hasPerm = hasConnect && hasScan
        val pm = context.packageManager
        val leSupported = pm.hasSystemFeature(PackageManager.FEATURE_BLUETOOTH_LE)

        val builder = AdapterInfo.newBuilder()
            .setAddress(resolveLocalAddress(bt, hasConnect))
            .setAvailable(bt != null)
            .setPermissionGranted(hasPerm)
            .setLeSupported(leSupported)

        if (bt == null) {
            return builder.setName(DEFAULT_ADAPTER_NAME).build()
        }

        val powered = runCatching { bt.isEnabled }.getOrDefault(false)
        builder.setPowered(powered)
        builder.setLePeripheralSupported(
            powered && runCatching { bt.isMultipleAdvertisementSupported }.getOrDefault(false),
        )

        if (!hasConnect) {
            return builder.setName(DEFAULT_ADAPTER_NAME).build()
        }

        val adapterName =
            runCatching { bt.name }.getOrNull().orEmpty().ifBlank { DEFAULT_ADAPTER_NAME }
        builder.setName(adapterName)
        if (hasScan) {
            builder.setDiscovering(runCatching { bt.isDiscovering }.getOrDefault(false))
        }
        val scanMode = runCatching { bt.scanMode }.getOrDefault(BluetoothAdapter.SCAN_MODE_NONE)
        builder.setDiscoverable(scanMode == BluetoothAdapter.SCAN_MODE_CONNECTABLE_DISCOVERABLE)

        val bonded = runCatching { bt.bondedDevices.orEmpty() }.getOrDefault(emptySet())
        for (device in bonded) {
            builder.addBondedDevices(buildBondedDevice(device))
        }
        return builder.build()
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
    suspend fun fetchUuids(address: String): UuidList {
        val builder = UuidList.newBuilder()
        if (!BluetoothPermissions.hasConnectPermission(context)) return builder.build()
        val bt = adapter ?: return builder.build()
        val norm = address.uppercase(Locale.US)
        val device = runCatching { bt.getRemoteDevice(norm) }.getOrNull() ?: return builder.build()

        runCatching { device.name }.getOrNull()?.let { builder.setName(it) }
        runCatching { device.bluetoothClass?.deviceClass }.getOrNull()?.let {
            builder.setClassOfDevice(it)
        }

        val cached = runCatching { device.uuids?.map { it.uuid.toString() }.orEmpty() }
            .getOrDefault(emptyList())
        if (cached.isNotEmpty()) {
            return builder.addAllUuids(cached).build()
        }

        val waiter = CompletableDeferred<List<String>>()
        pendingUuids[norm] = waiter
        try {
            val started = runCatching { device.fetchUuidsWithSdp() }.getOrDefault(false)
            if (started) {
                val resolved = withTimeoutOrNull(SDP_FETCH_TIMEOUT_MS) { waiter.await() }
                if (!resolved.isNullOrEmpty()) {
                    builder.addAllUuids(resolved)
                }
            }
        } finally {
            pendingUuids.remove(norm, waiter)
        }
        return builder.build()
    }

    private fun emitAdapterSnapshot() {
        onEvent(HostEvent.newBuilder().setAdapterChanged(snapshot()).build())
    }

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    private fun handleClassicDeviceFound(intent: Intent) {
        val device =
            parcelableExtra(intent, BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
                ?: return
        val rssi = intent.getShortExtra(BluetoothDevice.EXTRA_RSSI, DEFAULT_RSSI.toShort()).toInt()
        val name = if (BluetoothPermissions.hasConnectPermission(context)) {
            runCatching { device.name }.getOrNull().orEmpty()
        } else {
            ""
        }
        val eir = encodeNameEir(name)
        val found = DeviceFound.newBuilder()
            .setAddress(device.address.uppercase(Locale.US))
            .setAddressType(AddressType.ADDRESS_TYPE_BREDR)
            .setRssi(rssi)
            .setConnectable(true)
            .setEirData(ByteString.copyFrom(eir))
            .build()
        onEvent(HostEvent.newBuilder().setDeviceFound(found).build())
    }

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    private fun handleBondChanged(intent: Intent) {
        val device =
            parcelableExtra(intent, BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
                ?: return
        val state = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.BOND_NONE)
        if (state != BluetoothDevice.BOND_BONDED && state != BluetoothDevice.BOND_NONE) return
        val bondedDevice = if (BluetoothPermissions.hasConnectPermission(context)) {
            buildBondedDevice(device)
        } else {
            BondedDevice.newBuilder()
                .setAddress(device.address.uppercase(Locale.US))
                .setAddressType(resolveAddressType(device))
                .build()
        }
        val ev = BondStateChanged.newBuilder()
            .setDevice(bondedDevice)
            .setBonded(state == BluetoothDevice.BOND_BONDED)
            .build()
        onEvent(HostEvent.newBuilder().setBondChanged(ev).build())
    }

    private fun handleUuidBroadcast(intent: Intent) {
        val device =
            parcelableExtra(intent, BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
                ?: return
        val parcelables =
            parcelableArrayExtra(intent, BluetoothDevice.EXTRA_UUID, ParcelUuid::class.java)
        val uuids = parcelables.map { it.uuid.toString() }
        pendingUuids[device.address.uppercase(Locale.US)]?.complete(uuids)
    }

    @SuppressLint("MissingPermission") // Caller verified BLUETOOTH_CONNECT.
    private fun buildBondedDevice(device: BluetoothDevice): BondedDevice {
        val b = BondedDevice.newBuilder()
            .setAddress(device.address.uppercase(Locale.US))
            .setAddressType(resolveAddressType(device))
        runCatching { device.name }.getOrNull()?.let { b.setName(it) }
        runCatching { device.bluetoothClass?.deviceClass }.getOrNull()?.let {
            b.setClassOfDevice(it)
        }
        runCatching { device.uuids?.forEach { b.addUuids(it.uuid.toString()) } }.onFailure {}
        return b.build()
    }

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
        private const val DEFAULT_ADAPTER_NAME = "ASL Virtual Bluetooth"
        private const val ANDROID_PLACEHOLDER_ADDR = "02:00:00:00:00:00"
        private const val ZERO_ADDR = "00:00:00:00:00:00"
        private const val SYNTHETIC_LOCAL_ADDR = "02:41:53:4C:00:01"
        private const val DEFAULT_RSSI = -60
        private const val SDP_FETCH_TIMEOUT_MS = 10_000L

        @SuppressLint("MissingPermission") // Only inspects non-privileged type metadata.
        internal fun resolveAddressType(device: BluetoothDevice): AddressType {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) {
                return when (device.addressType) {
                    BluetoothDevice.ADDRESS_TYPE_PUBLIC -> AddressType.ADDRESS_TYPE_LE_PUBLIC
                    BluetoothDevice.ADDRESS_TYPE_RANDOM -> AddressType.ADDRESS_TYPE_LE_RANDOM
                    else -> AddressType.ADDRESS_TYPE_LE_PUBLIC
                }
            }
            return when (runCatching { device.type }.getOrDefault(BluetoothDevice.DEVICE_TYPE_LE)) {
                BluetoothDevice.DEVICE_TYPE_CLASSIC -> AddressType.ADDRESS_TYPE_BREDR
                else -> AddressType.ADDRESS_TYPE_LE_PUBLIC
            }
        }

        internal fun encodeNameEir(name: String): ByteArray {
            if (name.isEmpty()) return ByteArray(0)
            val bytes = name.toByteArray(Charsets.UTF_8)
            val len = minOf(bytes.size, 240)
            val out = ByteArrayOutputStream(len + 2)
            out.write(len + 1)
            out.write(0x09) // Complete Local Name AD type
            out.write(bytes, 0, len)
            return out.toByteArray()
        }

        // Fallback required for API 29–32 before getParcelableExtra(Class).
        @Suppress("DEPRECATION")
        private fun <T> parcelableExtra(intent: Intent, key: String, clazz: Class<T>): T? =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                intent.getParcelableExtra(key, clazz)
            } else {
                clazz.cast(intent.getParcelableExtra(key))
            }

        // Fallback required for API 29–32 before getParcelableArrayExtra(Class).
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
