package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothGattServer
import android.bluetooth.BluetoothGattServerCallback
import android.bluetooth.BluetoothGattService
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.content.Context
import android.os.Build
import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattService
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap

/**
 * Android public-SDK [GattPeripheralManager.Backend] wrapping [BluetoothGattServer] and translating
 * guest [NativeGattDatabase] definitions and central callbacks to and from [GattPeripheralManager].
 */
internal class AndroidGattServerBackend(
    private val context: Context,
    private val managerProvider: () -> BluetoothManager?,
) : GattPeripheralManager.Backend {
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

        @Volatile
        private var gattServer: BluetoothGattServer? = null

        fun attach(server: BluetoothGattServer) {
            gattServer = server
        }

        val gattCallback = object : BluetoothGattServerCallback() {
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
            for (svcInfo in database.services) {
                val service = buildService(svcInfo) ?: continue
                server.addService(service)
            }
            return true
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
                    val dPerms = descInfo.permissions.toInt().takeIf { it != 0 }
                        ?: DEFAULT_DESC_PERMS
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

    private companion object {
        const val DEFAULT_DESC_PERMS =
            BluetoothGattDescriptor.PERMISSION_READ or BluetoothGattDescriptor.PERMISSION_WRITE
        const val WRITE_PROPS =
            BluetoothGattCharacteristic.PROPERTY_WRITE or
                BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE
        val GAP_UUID: UUID = UUID.fromString("00001800-0000-1000-8000-00805f9b34fb")
        val GATT_UUID: UUID = UUID.fromString("00001801-0000-1000-8000-00805f9b34fb")

        fun parseUuid(raw: String): UUID? = runCatching { UUID.fromString(raw) }.getOrNull()

        fun deriveCharPermissions(properties: Int, explicit: Int): Int {
            if (explicit != 0) return explicit
            var perms = 0
            if (properties and BluetoothGattCharacteristic.PROPERTY_READ != 0) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_READ
            }
            if (properties and WRITE_PROPS != 0) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_WRITE
            }
            return perms
        }
    }
}
