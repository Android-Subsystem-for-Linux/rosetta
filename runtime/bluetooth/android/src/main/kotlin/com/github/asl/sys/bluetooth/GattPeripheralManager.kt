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
import com.github.asl.proto.bluetooth.GattDatabase
import com.github.asl.proto.bluetooth.GattServerNotify
import com.github.asl.proto.bluetooth.GattServerReply
import com.github.asl.proto.bluetooth.GattServerRequest
import com.github.asl.proto.bluetooth.GattServerResponse
import com.github.asl.proto.bluetooth.GattServerWrite
import com.github.asl.proto.bluetooth.GattServiceInfo
import com.github.asl.proto.bluetooth.HostEvent
import com.github.asl.proto.bluetooth.PeripheralConnected
import com.github.asl.proto.bluetooth.PeripheralDisconnected
import com.google.protobuf.ByteString
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.launch

/**
 * Hosts the local BLE GATT Server via Android's public [BluetoothGattServer] API, synchronizing
 * guest-defined services and bridging central read/write/notify callbacks onto a gRPC stream.
 */
internal class GattPeripheralManager(
    private val context: Context,
    private val managerProvider: () -> BluetoothManager?,
    onSessionEvent: (sessionId: String, event: HostEvent) -> Unit,
) {
    private data class PendingReply(
        val device: BluetoothDevice,
        val requestId: Int,
        val offset: Int,
    )

    private val serverLock = Any()
    private var gattServer: BluetoothGattServer? = null
    private var serverOwnerSession: String? = null
    private val charToHandle = ConcurrentHashMap<BluetoothGattCharacteristic, Int>()
    private val handleToChar = ConcurrentHashMap<Int, BluetoothGattCharacteristic>()
    private val descToHandle = ConcurrentHashMap<BluetoothGattDescriptor, Int>()
    private val connectedCentrals = ConcurrentHashMap<String, BluetoothDevice>()
    private val pendingReplies = ConcurrentHashMap<Int, PendingReply>()

    @Volatile
    private var serverEventChannel: Channel<GattServerRequest>? = null

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
    fun syncGattServer(sessionId: String, database: GattDatabase): Boolean {
        if (!BluetoothPermissions.hasConnectPermission(context)) return false
        val manager = managerProvider() ?: return false
        synchronized(serverLock) {
            val server = gattServer ?: manager.openGattServer(context, serverCallback).also {
                gattServer = it
            } ?: return false
            serverOwnerSession = sessionId
            server.clearServices()
            charToHandle.clear()
            handleToChar.clear()
            descToHandle.clear()
            for (svcProto in database.servicesList) {
                val service = buildService(svcProto) ?: continue
                server.addService(service)
            }
            return true
        }
    }

    fun serverEvents(responses: Flow<GattServerResponse>): Flow<GattServerRequest> = channelFlow {
        val outgoing = Channel<GattServerRequest>(Channel.BUFFERED)
        serverEventChannel = outgoing
        try {
            coroutineScope {
                val sender = launch { for (req in outgoing) send(req) }
                try {
                    responses.collect { resp ->
                        when (resp.kindCase) {
                            GattServerResponse.KindCase.REPLY -> handleReply(resp.reply)
                            GattServerResponse.KindCase.NOTIFY -> handleNotify(resp.notify)
                            else -> Unit
                        }
                    }
                } finally {
                    outgoing.close()
                }
                sender.join()
            }
        } finally {
            if (serverEventChannel === outgoing) serverEventChannel = null
            outgoing.close()
        }
    }

    fun releaseSession(sessionId: String) = synchronized(serverLock) {
        if (serverOwnerSession == sessionId) closeGattServerLocked()
    }

    fun close() = synchronized(serverLock) { closeGattServerLocked() }

    private fun buildService(svcProto: GattServiceInfo): BluetoothGattService? {
        val svcUuid = parseUuid(svcProto.uuid) ?: return null
        if (svcUuid == GAP_UUID || svcUuid == GATT_UUID) return null
        val svcType = if (svcProto.primary) {
            BluetoothGattService.SERVICE_TYPE_PRIMARY
        } else {
            BluetoothGattService.SERVICE_TYPE_SECONDARY
        }
        val service = BluetoothGattService(svcUuid, svcType)
        for (chProto in svcProto.characteristicsList) {
            val chUuid = parseUuid(chProto.uuid) ?: continue
            val perms = deriveCharPermissions(chProto.properties, chProto.permissions)
            val ch = BluetoothGattCharacteristic(chUuid, chProto.properties, perms)
            for (descProto in chProto.descriptorsList) {
                val dUuid = parseUuid(descProto.uuid) ?: continue
                val dPerms = descProto.permissions.takeIf { it != 0 } ?: DEFAULT_DESC_PERMS
                val desc = BluetoothGattDescriptor(dUuid, dPerms)
                ch.addDescriptor(desc)
                descToHandle[desc] = descProto.handle
            }
            service.addCharacteristic(ch)
            charToHandle[ch] = chProto.valueHandle
            handleToChar[chProto.valueHandle] = ch
        }
        return service
    }

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
    private fun closeGattServerLocked() {
        serverOwnerSession = null
        charToHandle.clear()
        handleToChar.clear()
        descToHandle.clear()
        connectedCentrals.clear()
        pendingReplies.clear()
        if (BluetoothPermissions.hasConnectPermission(context)) {
            runCatching { gattServer?.close() }.onFailure {}
        }
        gattServer = null
    }

    @SuppressLint("MissingPermission") // Guarded via permittedServer().
    private fun handleReply(reply: GattServerReply) {
        val pending = pendingReplies.remove(reply.requestId) ?: return
        val server = permittedServer() ?: return
        runCatching {
            server.sendResponse(
                pending.device,
                pending.requestId,
                reply.attStatus,
                pending.offset,
                reply.value.toByteArray(),
            )
        }.onFailure {}
    }

    @Suppress("DEPRECATION") // Legacy setValue + notifyCharacteristicChanged needed on API 29–32.
    @SuppressLint("MissingPermission") // Guarded via permittedServer().
    private fun handleNotify(notify: GattServerNotify) {
        val server = permittedServer() ?: return
        val ch = handleToChar[notify.valueHandle] ?: return
        val targets = if (notify.remoteAddress.isNotEmpty()) {
            listOfNotNull(connectedCentrals[notify.remoteAddress.uppercase(Locale.US)])
        } else {
            connectedCentrals.values.toList()
        }
        val payload = notify.value.toByteArray()
        for (device in targets) {
            runCatching {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                    server.notifyCharacteristicChanged(device, ch, notify.indication, payload)
                } else {
                    ch.value = payload
                    server.notifyCharacteristicChanged(device, ch, notify.indication)
                }
            }.onFailure {}
        }
    }

    private val serverCallback = object : BluetoothGattServerCallback() {
        override fun onConnectionStateChange(device: BluetoothDevice, status: Int, newState: Int) {
            val addr = device.address.uppercase(Locale.US)
            val owner = synchronized(serverLock) { serverOwnerSession } ?: return
            val addrType = AdapterMonitor.resolveAddressType(device)
            if (newState == BluetoothProfile.STATE_CONNECTED) {
                connectedCentrals[addr] = device
                val ev = PeripheralConnected.newBuilder()
                    .setAddress(addr).setAddressType(addrType).setMtu(DEFAULT_MTU)
                onSessionEvent(owner, HostEvent.newBuilder().setPeripheralConnected(ev).build())
            } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                connectedCentrals.remove(addr)
                val ev = PeripheralDisconnected.newBuilder()
                    .setAddress(addr).setAddressType(addrType)
                onSessionEvent(owner, HostEvent.newBuilder().setPeripheralDisconnected(ev).build())
            }
        }

        override fun onCharacteristicReadRequest(
            device: BluetoothDevice,
            requestId: Int,
            offset: Int,
            characteristic: BluetoothGattCharacteristic,
        ) = dispatchRead(device, requestId, offset, charToHandle[characteristic])

        override fun onDescriptorReadRequest(
            device: BluetoothDevice,
            requestId: Int,
            offset: Int,
            descriptor: BluetoothGattDescriptor,
        ) = dispatchRead(device, requestId, offset, descToHandle[descriptor])

        override fun onCharacteristicWriteRequest(
            device: BluetoothDevice,
            requestId: Int,
            characteristic: BluetoothGattCharacteristic,
            preparedWrite: Boolean,
            responseNeeded: Boolean,
            offset: Int,
            value: ByteArray?,
        ) {
            val handle = charToHandle[characteristic]
            dispatchWrite(device, requestId, handle, offset, value, preparedWrite, responseNeeded)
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
            val handle = descToHandle[descriptor]
            dispatchWrite(device, requestId, handle, offset, value, preparedWrite, responseNeeded)
        }

        override fun onExecuteWrite(device: BluetoothDevice, requestId: Int, execute: Boolean) =
            enqueueRequest(device, requestId, 0, true, BluetoothGatt.GATT_FAILURE) {
                setExecuteWrite(execute)
            }
    }

    private fun dispatchRead(device: BluetoothDevice, requestId: Int, offset: Int, handle: Int?) {
        if (handle == null) {
            sendImmediateError(device, requestId, BluetoothGatt.GATT_READ_NOT_PERMITTED)
            return
        }
        enqueueRequest(device, requestId, offset, true, BluetoothGatt.GATT_READ_NOT_PERMITTED) {
            setHandle(handle).setOffset(offset).setIsRead(true)
        }
    }

    private fun dispatchWrite(
        device: BluetoothDevice,
        requestId: Int,
        handle: Int?,
        offset: Int,
        value: ByteArray?,
        preparedWrite: Boolean,
        responseNeeded: Boolean,
    ) {
        val status = BluetoothGatt.GATT_WRITE_NOT_PERMITTED
        if (handle == null) {
            if (responseNeeded) sendImmediateError(device, requestId, status)
            return
        }
        val write = GattServerWrite.newBuilder()
            .setValue(ByteString.copyFrom(value ?: ByteArray(0)))
            .setResponseNeeded(responseNeeded)
            .setPreparedWrite(preparedWrite)
        enqueueRequest(device, requestId, offset, responseNeeded, status) {
            setHandle(handle).setOffset(offset).setWrite(write)
        }
    }

    private fun enqueueRequest(
        device: BluetoothDevice,
        requestId: Int,
        offset: Int,
        responseNeeded: Boolean,
        unavailableStatus: Int,
        populate: GattServerRequest.Builder.() -> GattServerRequest.Builder,
    ) {
        val ch = serverEventChannel
        if (ch == null) {
            if (responseNeeded) sendImmediateError(device, requestId, unavailableStatus)
            return
        }
        if (responseNeeded) {
            pendingReplies[requestId] = PendingReply(device, requestId, offset)
        }
        val req = GattServerRequest.newBuilder()
            .setRequestId(requestId)
            .setRemoteAddress(device.address.uppercase(Locale.US))
            .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
            .populate()
            .build()
        if (ch.trySend(req).isFailure && responseNeeded) {
            pendingReplies.remove(requestId)
            sendImmediateError(device, requestId, BluetoothGatt.GATT_FAILURE)
        }
    }

    private fun permittedServer(): BluetoothGattServer? =
        if (BluetoothPermissions.hasConnectPermission(context)) {
            synchronized(serverLock) { gattServer }
        } else {
            null
        }

    @SuppressLint("MissingPermission") // Guarded via permittedServer().
    private fun sendImmediateError(device: BluetoothDevice, requestId: Int, status: Int) {
        val server = permittedServer() ?: return
        runCatching { server.sendResponse(device, requestId, status, 0, null) }.onFailure {}
    }

    companion object {
        private const val DEFAULT_MTU = 23
        private const val DEFAULT_DESC_PERMS =
            BluetoothGattDescriptor.PERMISSION_READ or BluetoothGattDescriptor.PERMISSION_WRITE
        private const val WRITE_PROPS =
            BluetoothGattCharacteristic.PROPERTY_WRITE or
                BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE
        private val GAP_UUID = UUID.fromString("00001800-0000-1000-8000-00805f9b34fb")
        private val GATT_UUID = UUID.fromString("00001801-0000-1000-8000-00805f9b34fb")

        private fun parseUuid(raw: String): UUID? = runCatching { UUID.fromString(raw) }.getOrNull()

        private fun deriveCharPermissions(properties: Int, explicit: Int): Int {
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
