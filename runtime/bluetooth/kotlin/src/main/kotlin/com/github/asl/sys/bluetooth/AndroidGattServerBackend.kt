package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothGattServer
import android.bluetooth.BluetoothGattServerCallback
import android.bluetooth.BluetoothGattService
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.content.Context
import android.os.Build
import android.util.Log
import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattService
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicReference

/**
 * Android public-SDK [GattPeripheralManager.Backend] wrapping [BluetoothGattServer] and translating
 * guest [NativeGattDatabase] definitions and central callbacks to and from [GattPeripheralManager].
 */
internal class AndroidGattServerBackend(
    private val context: Context,
    private val managerProvider: () -> BluetoothManager?,
) : GattPeripheralManager.Backend {
    /**
     * Serializes [BluetoothGattServer.addService] calls one at a time, awaiting each
     * [BluetoothGattServerCallback.onServiceAdded] callback before submitting the next service.
     * Android's BluetoothGattServer silently drops concurrent `addService` calls.
     */
    internal class ServiceAddSequencer(private val timeoutMs: Long = SERVICE_ADD_TIMEOUT_MS) {
        private class PendingAdd(
            val uuid: UUID,
            val latch: CountDownLatch = CountDownLatch(1),
            @Volatile var status: Int = BluetoothGatt.GATT_FAILURE,
        )

        private val pending = AtomicReference<PendingAdd?>(null)

        fun <T> addAll(services: List<T>, uuidOf: (T) -> UUID, submit: (T) -> Boolean): Boolean {
            for (service in services) {
                if (!addOne(service, uuidOf(service), submit)) {
                    return false
                }
            }
            return true
        }

        fun onServiceAdded(status: Int, uuid: UUID) {
            val current = pending.get() ?: return
            if (current.uuid == uuid) {
                current.status = status
                current.latch.countDown()
            }
        }

        fun cancel() {
            pending.getAndSet(null)?.let {
                it.status = BluetoothGatt.GATT_FAILURE
                it.latch.countDown()
            }
        }

        private fun <T> addOne(service: T, uuid: UUID, submit: (T) -> Boolean): Boolean {
            val waiter = PendingAdd(uuid)
            pending.set(waiter)
            val added: Boolean
            try {
                added = if (!submit(service)) {
                    false
                } else if (!waiter.latch.await(timeoutMs, TimeUnit.MILLISECONDS)) {
                    Log.w(BluetoothTrade.TAG, "Timed out waiting for onServiceAdded($uuid)")
                    false
                } else {
                    waiter.status == BluetoothGatt.GATT_SUCCESS
                }
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                return false
            } finally {
                pending.compareAndSet(waiter, null)
            }
            return added
        }
    }

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
    override fun openServer(
        callbacks: GattPeripheralManager.ServerCallbacks,
    ): GattPeripheralManager.ServerHandle? {
        if (!BluetoothPermissions.hasConnectPermission(context)) return null
        val manager = managerProvider() ?: return null
        val handle = AndroidServerHandle(context, callbacks)
        val server = manager.openGattServer(context, handle.gattCallback) ?: return null
        handle.attach(server)
        return handle
    }

    private class AndroidServerHandle(
        private val context: Context,
        callbacks: GattPeripheralManager.ServerCallbacks,
    ) : GattPeripheralManager.ServerHandle {
        private val charToHandle = ConcurrentHashMap<BluetoothGattCharacteristic, Int>()
        private val handleToChar = ConcurrentHashMap<Int, BluetoothGattCharacteristic>()
        private val descToHandle = ConcurrentHashMap<BluetoothGattDescriptor, Int>()
        private val connectedCentrals = ConcurrentHashMap<String, BluetoothDevice>()
        private val pendingDevices = ConcurrentHashMap<Int, BluetoothDevice>()
        private val serviceSequencer = ServiceAddSequencer()

        @Volatile
        private var gattServer: BluetoothGattServer? = null

        fun attach(server: BluetoothGattServer) {
            gattServer = server
        }

        val gattCallback = object : BluetoothGattServerCallback() {
            override fun onServiceAdded(status: Int, service: BluetoothGattService) {
                serviceSequencer.onServiceAdded(status, service.uuid)
            }

            override fun onConnectionStateChange(
                device: BluetoothDevice,
                status: Int,
                newState: Int,
            ) {
                val addr = device.address.uppercase(Locale.US)
                val addrType = AdapterMonitor.resolveAddressType(device)
                if (newState == BluetoothProfile.STATE_CONNECTED) {
                    connectedCentrals[addr] = device
                    callbacks.onCentralConnectionChanged(addr, addrType, true)
                } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                    connectedCentrals.remove(addr)
                    callbacks.onCentralConnectionChanged(addr, addrType, false)
                }
            }

            override fun onCharacteristicReadRequest(
                device: BluetoothDevice,
                requestId: Int,
                offset: Int,
                characteristic: BluetoothGattCharacteristic,
            ) {
                pendingDevices[requestId] = device
                callbacks.onReadRequest(
                    device.address.uppercase(Locale.US),
                    AdapterMonitor.resolveAddressType(device),
                    requestId,
                    offset,
                    charToHandle[characteristic],
                )
            }

            override fun onDescriptorReadRequest(
                device: BluetoothDevice,
                requestId: Int,
                offset: Int,
                descriptor: BluetoothGattDescriptor,
            ) {
                pendingDevices[requestId] = device
                callbacks.onReadRequest(
                    device.address.uppercase(Locale.US),
                    AdapterMonitor.resolveAddressType(device),
                    requestId,
                    offset,
                    descToHandle[descriptor],
                )
            }

            override fun onCharacteristicWriteRequest(
                device: BluetoothDevice,
                requestId: Int,
                characteristic: BluetoothGattCharacteristic,
                preparedWrite: Boolean,
                responseNeeded: Boolean,
                offset: Int,
                value: ByteArray?,
            ) {
                if (responseNeeded) pendingDevices[requestId] = device
                callbacks.onWriteRequest(
                    GattPeripheralManager.WriteRequest(
                        address = device.address.uppercase(Locale.US),
                        addressType = AdapterMonitor.resolveAddressType(device),
                        requestId = requestId,
                        handle = charToHandle[characteristic],
                        offset = offset,
                        value = value ?: ByteArray(0),
                        preparedWrite = preparedWrite,
                        responseNeeded = responseNeeded,
                    ),
                )
            }

            override fun onDescriptorWriteRequest(
                device: BluetoothDevice,
                requestId: Int,
                descriptor: BluetoothGattDescriptor,
                preparedWrite: Boolean,
                responseNeeded: Boolean,
                offset: Int,
                value: ByteArray?,
            ) {
                if (responseNeeded) pendingDevices[requestId] = device
                callbacks.onWriteRequest(
                    GattPeripheralManager.WriteRequest(
                        address = device.address.uppercase(Locale.US),
                        addressType = AdapterMonitor.resolveAddressType(device),
                        requestId = requestId,
                        handle = descToHandle[descriptor],
                        offset = offset,
                        value = value ?: ByteArray(0),
                        preparedWrite = preparedWrite,
                        responseNeeded = responseNeeded,
                    ),
                )
            }

            override fun onExecuteWrite(device: BluetoothDevice, requestId: Int, execute: Boolean) {
                pendingDevices[requestId] = device
                callbacks.onExecuteWrite(
                    device.address.uppercase(Locale.US),
                    AdapterMonitor.resolveAddressType(device),
                    requestId,
                    execute,
                )
            }
        }

        @SuppressLint("MissingPermission") // Guarded via permittedServer().
        override fun syncServices(database: NativeGattDatabase): Boolean {
            val server = permittedServer() ?: return false
            server.clearServices()
            charToHandle.clear()
            handleToChar.clear()
            descToHandle.clear()
            val built = database.services.mapNotNull { buildService(it) }
            return serviceSequencer.addAll(built, { it.uuid }) { svc -> server.addService(svc) }
        }

        @SuppressLint("MissingPermission") // Guarded via permittedServer().
        override fun sendResponse(
            remoteAddress: String,
            requestId: Int,
            status: Int,
            offset: Int,
            value: ByteArray?,
        ) {
            val device = pendingDevices.remove(requestId) ?: connectedCentrals[remoteAddress]
                ?: return
            val server = permittedServer() ?: return
            runCatching {
                server.sendResponse(device, requestId, status, offset, value)
            }.onFailure {}
        }

        // Legacy setValue + notifyCharacteristicChanged is required on API 29-32.
        @Suppress("DEPRECATION")
        @SuppressLint("MissingPermission") // Guarded via permittedServer().
        override fun notifyCharacteristic(
            remoteAddress: String?,
            valueHandle: Int,
            indication: Boolean,
            value: ByteArray,
        ) {
            val server = permittedServer() ?: return
            val ch = handleToChar[valueHandle] ?: return
            val targets = if (remoteAddress != null) {
                listOfNotNull(connectedCentrals[remoteAddress])
            } else {
                connectedCentrals.values.toList()
            }
            for (device in targets) {
                runCatching {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        server.notifyCharacteristicChanged(device, ch, indication, value)
                    } else {
                        ch.value = value
                        server.notifyCharacteristicChanged(device, ch, indication)
                    }
                }.onFailure {}
            }
        }

        @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
        override fun close() {
            serviceSequencer.cancel()
            charToHandle.clear()
            handleToChar.clear()
            descToHandle.clear()
            connectedCentrals.clear()
            pendingDevices.clear()
            val server = gattServer
            gattServer = null
            if (server != null && BluetoothPermissions.hasConnectPermission(context)) {
                runCatching { server.close() }.onFailure {}
            }
        }

        private fun permittedServer(): BluetoothGattServer? =
            if (BluetoothPermissions.hasConnectPermission(context)) gattServer else null

        private fun buildService(svcInfo: NativeGattService): BluetoothGattService? {
            val svcUuid = parseUuid(svcInfo.uuid) ?: return null
            if (svcUuid == GAP_UUID || svcUuid == GATT_UUID) return null
            val svcType = if (svcInfo.primary) {
                BluetoothGattService.SERVICE_TYPE_PRIMARY
            } else {
                BluetoothGattService.SERVICE_TYPE_SECONDARY
            }
            val service = BluetoothGattService(svcUuid, svcType)
            for (chInfo in svcInfo.characteristics) {
                val chUuid = parseUuid(chInfo.uuid) ?: continue
                val props = chInfo.properties.toInt()
                val perms = deriveCharPermissions(props, chInfo.permissions.toInt())
                val ch = BluetoothGattCharacteristic(chUuid, props, perms)
                for (descInfo in chInfo.descriptors) {
                    val dUuid = parseUuid(descInfo.uuid) ?: continue
                    val dPerms = deriveDescPermissions(descInfo.permissions.toInt())
                    val desc = BluetoothGattDescriptor(dUuid, dPerms)
                    ch.addDescriptor(desc)
                    descToHandle[desc] = descInfo.handle.toInt()
                }
                service.addCharacteristic(ch)
                val valHandle = chInfo.valueHandle.toInt()
                charToHandle[ch] = valHandle
                handleToChar[valHandle] = ch
            }
            return service
        }
    }

    internal companion object {
        // BlueZ `BT_ATT_PERM_*` constants from BlueZ 5.88 `src/shared/att-types.h`.
        const val BT_ATT_PERM_READ = 0x0001
        const val BT_ATT_PERM_WRITE = 0x0002
        const val BT_ATT_PERM_READ_ENCRYPT = 0x0004
        const val BT_ATT_PERM_WRITE_ENCRYPT = 0x0008
        const val BT_ATT_PERM_READ_AUTHEN = 0x0010
        const val BT_ATT_PERM_WRITE_AUTHEN = 0x0020
        const val BT_ATT_PERM_NONE = 0x0080
        const val BT_ATT_PERM_READ_SECURE = 0x0100
        const val BT_ATT_PERM_WRITE_SECURE = 0x0200

        private const val SERVICE_ADD_TIMEOUT_MS = 5_000L
        private const val DEFAULT_DESC_PERMS =
            BluetoothGattDescriptor.PERMISSION_READ or BluetoothGattDescriptor.PERMISSION_WRITE
        private const val WRITE_PROPS =
            BluetoothGattCharacteristic.PROPERTY_WRITE or
                BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE
        private val GAP_UUID: UUID = UUID.fromString("00001800-0000-1000-8000-00805f9b34fb")
        private val GATT_UUID: UUID = UUID.fromString("00001801-0000-1000-8000-00805f9b34fb")

        private fun parseUuid(raw: String): UUID? = runCatching { UUID.fromString(raw) }.getOrNull()

        /**
         * Translates BlueZ `BT_ATT_PERM_*` bits explicitly to Android
         * `BluetoothGattCharacteristic.PERMISSION_*` bits, selecting the strongest security level
         * per direction so encrypted/MITM attributes are not weakened by plain read/write flags.
         * Falls back to property-derived permissions when `bluezPermissions == 0` (the value
         * recorded by BlueZ `bt_gatt_client` remote ATT discovery).
         */
        fun deriveCharPermissions(properties: Int, bluezPermissions: Int): Int {
            if (bluezPermissions != 0) {
                return translateBluezCharPermissions(bluezPermissions)
            }
            var perms = 0
            if (properties and BluetoothGattCharacteristic.PROPERTY_READ != 0) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_READ
            }
            if (properties and WRITE_PROPS != 0) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_WRITE
            }
            if (properties and BluetoothGattCharacteristic.PROPERTY_SIGNED_WRITE != 0) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_WRITE_SIGNED
            }
            return perms
        }

        fun deriveDescPermissions(bluezPermissions: Int): Int {
            if (bluezPermissions == 0) return DEFAULT_DESC_PERMS
            var perms = 0
            perms = perms or when {
                bluezPermissions and (BT_ATT_PERM_READ_AUTHEN or BT_ATT_PERM_READ_SECURE) != 0 ->
                    BluetoothGattDescriptor.PERMISSION_READ_ENCRYPTED_MITM

                bluezPermissions and BT_ATT_PERM_READ_ENCRYPT != 0 ->
                    BluetoothGattDescriptor.PERMISSION_READ_ENCRYPTED

                bluezPermissions and BT_ATT_PERM_READ != 0 ->
                    BluetoothGattDescriptor.PERMISSION_READ

                else -> 0
            }
            perms = perms or when {
                bluezPermissions and (BT_ATT_PERM_WRITE_AUTHEN or BT_ATT_PERM_WRITE_SECURE) != 0 ->
                    BluetoothGattDescriptor.PERMISSION_WRITE_ENCRYPTED_MITM

                bluezPermissions and BT_ATT_PERM_WRITE_ENCRYPT != 0 ->
                    BluetoothGattDescriptor.PERMISSION_WRITE_ENCRYPTED

                bluezPermissions and BT_ATT_PERM_WRITE != 0 ->
                    BluetoothGattDescriptor.PERMISSION_WRITE

                else -> 0
            }
            return perms
        }

        private fun translateBluezCharPermissions(bluezPermissions: Int): Int {
            var perms = 0
            perms = perms or when {
                bluezPermissions and (BT_ATT_PERM_READ_AUTHEN or BT_ATT_PERM_READ_SECURE) != 0 ->
                    BluetoothGattCharacteristic.PERMISSION_READ_ENCRYPTED_MITM

                bluezPermissions and BT_ATT_PERM_READ_ENCRYPT != 0 ->
                    BluetoothGattCharacteristic.PERMISSION_READ_ENCRYPTED

                bluezPermissions and BT_ATT_PERM_READ != 0 ->
                    BluetoothGattCharacteristic.PERMISSION_READ

                else -> 0
            }
            perms = perms or when {
                bluezPermissions and (BT_ATT_PERM_WRITE_AUTHEN or BT_ATT_PERM_WRITE_SECURE) != 0 ->
                    BluetoothGattCharacteristic.PERMISSION_WRITE_ENCRYPTED_MITM

                bluezPermissions and BT_ATT_PERM_WRITE_ENCRYPT != 0 ->
                    BluetoothGattCharacteristic.PERMISSION_WRITE_ENCRYPTED

                bluezPermissions and BT_ATT_PERM_WRITE != 0 ->
                    BluetoothGattCharacteristic.PERMISSION_WRITE

                else -> 0
            }
            return perms
        }
    }
}
