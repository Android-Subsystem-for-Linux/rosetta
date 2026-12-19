package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothGattServer
import android.bluetooth.BluetoothGattServerCallback
import android.bluetooth.BluetoothGattService
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.le.AdvertiseData
import android.bluetooth.le.AdvertisingSet
import android.bluetooth.le.AdvertisingSetCallback
import android.bluetooth.le.AdvertisingSetParameters
import android.content.Context
import android.os.Build
import android.os.ParcelUuid
import android.util.Log
import com.github.asl.proto.bluetooth.AdvertisingRequest
import com.github.asl.proto.bluetooth.GattDatabase
import com.github.asl.proto.bluetooth.GattServerNotify
import com.github.asl.proto.bluetooth.GattServerReply
import com.github.asl.proto.bluetooth.GattServerRequest
import com.github.asl.proto.bluetooth.GattServerResponse
import com.github.asl.proto.bluetooth.GattServerWrite
import com.github.asl.proto.bluetooth.HostEvent
import com.github.asl.proto.bluetooth.PeripheralConnected
import com.github.asl.proto.bluetooth.PeripheralDisconnected
import com.google.protobuf.ByteString
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.launch

/**
 * Hosts M4 BLE Peripheral functionality (Advertising via [android.bluetooth.le.BluetoothLeAdvertiser]
 * and local GATT Server via [BluetoothGattServer]) using strictly public Android SDK APIs.
 */
internal class GattPeripheralManager(
    private val context: Context,
    private val managerProvider: () -> BluetoothManager?,
    private val adapterProvider: () -> BluetoothAdapter?,
    onSessionEvent: (sessionId: String, event: HostEvent) -> Unit,
) {
    private data class AdvKey(val sessionId: String, val instance: Int)

    private data class PendingReply(
        val device: BluetoothDevice,
        val requestId: Int,
        val offset: Int,
    )

    private val advCallbacks = ConcurrentHashMap<AdvKey, AdvertisingSetCallback>()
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

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasAdvertisePermission.
    fun setAdvertising(request: AdvertisingRequest): Boolean {
        if (!BluetoothPermissions.hasAdvertisePermission(context)) return false
        val advertiser = adapterProvider()?.bluetoothLeAdvertiser ?: return false
        val key = AdvKey(request.sessionId, request.instance)

        if (!request.enabled) {
            if (request.instance == 0) {
                releaseSessionAdvertising(request.sessionId)
            } else {
                advCallbacks.remove(key)?.let { cb ->
                    runCatching { advertiser.stopAdvertisingSet(cb) }.onFailure {}
                    Unit
                }
            }
            return true
        }

        advCallbacks.remove(key)?.let { prev ->
            runCatching { advertiser.stopAdvertisingSet(prev) }.onFailure {}
            Unit
        }
        val params = AdvertisingSetParameters.Builder()
            .setLegacyMode(true)
            .setConnectable(request.connectable)
            .setScannable(request.scannable || request.connectable)
            .setInterval(AdvertisingSetParameters.INTERVAL_MEDIUM)
            .setTxPowerLevel(AdvertisingSetParameters.TX_POWER_MEDIUM)
            .build()
        val advData = parseAdvertiseData(request.advData.toByteArray())
        val scanRsp = parseAdvertiseData(request.scanRspData.toByteArray())
        val callback = object : AdvertisingSetCallback() {
            override fun onAdvertisingSetStarted(
                advertisingSet: AdvertisingSet?,
                txPower: Int,
                status: Int,
            ) {
                if (status != ADVERTISE_SUCCESS) {
                    Log.w(BluetoothTrade.TAG, "BLE advertising start failed status=$status")
                }
            }
        }
        return try {
            val durationTicks = (request.timeoutSeconds * 100).coerceIn(0, 65_535)
            advertiser.startAdvertisingSet(
                params,
                advData,
                scanRsp,
                null,
                null,
                durationTicks,
                0,
                callback,
            )
            advCallbacks[key] = callback
            true
        } catch (error: SecurityException) {
            Log.w(BluetoothTrade.TAG, "BLE advertising denied by Android", error)
            false
        }
    }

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
                val svcUuid = runCatching { UUID.fromString(svcProto.uuid) }.getOrNull() ?: continue
                if (isSystemManagedService(svcUuid)) continue
                val svcType = if (svcProto.primary) {
                    BluetoothGattService.SERVICE_TYPE_PRIMARY
                } else {
                    BluetoothGattService.SERVICE_TYPE_SECONDARY
                }
                val service = BluetoothGattService(svcUuid, svcType)
                for (chProto in svcProto.characteristicsList) {
                    val chUuid =
                        runCatching { UUID.fromString(chProto.uuid) }.getOrNull() ?: continue
                    val perms = deriveCharPermissions(chProto.properties, chProto.permissions)
                    val ch = BluetoothGattCharacteristic(chUuid, chProto.properties, perms)
                    for (descProto in chProto.descriptorsList) {
                        val dUuid =
                            runCatching { UUID.fromString(descProto.uuid) }.getOrNull() ?: continue
                        val dPerms = if (descProto.permissions != 0) {
                            descProto.permissions
                        } else {
                            BluetoothGattDescriptor.PERMISSION_READ or
                                BluetoothGattDescriptor.PERMISSION_WRITE
                        }
                        val desc = BluetoothGattDescriptor(dUuid, dPerms)
                        ch.addDescriptor(desc)
                        descToHandle[desc] = descProto.handle
                    }
                    service.addCharacteristic(ch)
                    charToHandle[ch] = chProto.valueHandle
                    handleToChar[chProto.valueHandle] = ch
                }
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
                val sender = launch {
                    for (req in outgoing) {
                        send(req)
                    }
                }
                try {
                    responses.collect { resp ->
                        when (resp.kindCase) {
                            GattServerResponse.KindCase.REPLY -> handleReply(resp.reply)

                            GattServerResponse.KindCase.NOTIFY -> handleNotify(resp.notify)

                            GattServerResponse.KindCase.REGISTER,
                            GattServerResponse.KindCase.KIND_NOT_SET,
                            null,
                            -> Unit
                        }
                    }
                } finally {
                    outgoing.close()
                }
                sender.join()
            }
        } finally {
            if (serverEventChannel === outgoing) {
                serverEventChannel = null
            }
            outgoing.close()
        }
    }

    fun releaseSession(sessionId: String) {
        releaseSessionAdvertising(sessionId)
        synchronized(serverLock) {
            if (serverOwnerSession == sessionId) {
                closeGattServerLocked()
            }
        }
    }

    fun close() {
        val advertiser = adapterProvider()?.bluetoothLeAdvertiser
        val cbs = advCallbacks.values.toList()
        advCallbacks.clear()
        if (advertiser != null && BluetoothPermissions.hasAdvertisePermission(context)) {
            cbs.forEach { cb -> runCatching { advertiser.stopAdvertisingSet(cb) }.onFailure {} }
        }
        synchronized(serverLock) {
            closeGattServerLocked()
        }
    }

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasAdvertisePermission.
    private fun releaseSessionAdvertising(sessionId: String) {
        val advertiser = adapterProvider()?.bluetoothLeAdvertiser
        val keys = advCallbacks.keys.filter { it.sessionId == sessionId }
        for (k in keys) {
            val cb = advCallbacks.remove(k) ?: continue
            if (advertiser != null && BluetoothPermissions.hasAdvertisePermission(context)) {
                runCatching { advertiser.stopAdvertisingSet(cb) }.onFailure {}
            }
        }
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

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
    private fun handleReply(reply: GattServerReply) {
        val pending = pendingReplies.remove(reply.requestId) ?: return
        if (!BluetoothPermissions.hasConnectPermission(context)) return
        val server = synchronized(serverLock) { gattServer } ?: return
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
    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
    private fun handleNotify(notify: GattServerNotify) {
        if (!BluetoothPermissions.hasConnectPermission(context)) return
        val server = synchronized(serverLock) { gattServer } ?: return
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
                onSessionEvent(
                    owner,
                    HostEvent.newBuilder()
                        .setPeripheralConnected(
                            PeripheralConnected.newBuilder()
                                .setAddress(addr)
                                .setAddressType(addrType)
                                .setMtu(23)
                                .build(),
                        )
                        .build(),
                )
            } else if (newState == BluetoothProfile.STATE_DISCONNECTED) {
                connectedCentrals.remove(addr)
                onSessionEvent(
                    owner,
                    HostEvent.newBuilder()
                        .setPeripheralDisconnected(
                            PeripheralDisconnected.newBuilder()
                                .setAddress(addr)
                                .setAddressType(addrType)
                                .build(),
                        )
                        .build(),
                )
            }
        }

        override fun onCharacteristicReadRequest(
            device: BluetoothDevice,
            requestId: Int,
            offset: Int,
            characteristic: BluetoothGattCharacteristic,
        ) {
            dispatchRead(device, requestId, offset, charToHandle[characteristic])
        }

        override fun onDescriptorReadRequest(
            device: BluetoothDevice,
            requestId: Int,
            offset: Int,
            descriptor: BluetoothGattDescriptor,
        ) {
            dispatchRead(device, requestId, offset, descToHandle[descriptor])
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
            dispatchWrite(
                device,
                requestId,
                charToHandle[characteristic],
                offset,
                value ?: ByteArray(0),
                preparedWrite,
                responseNeeded,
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
            dispatchWrite(
                device,
                requestId,
                descToHandle[descriptor],
                offset,
                value ?: ByteArray(0),
                preparedWrite,
                responseNeeded,
            )
        }

        override fun onExecuteWrite(device: BluetoothDevice, requestId: Int, execute: Boolean) {
            val ch = serverEventChannel
            if (ch == null) {
                sendImmediateError(device, requestId, BluetoothGatt.GATT_FAILURE)
                return
            }
            pendingReplies[requestId] = PendingReply(device, requestId, 0)
            val req = GattServerRequest.newBuilder()
                .setRequestId(requestId)
                .setRemoteAddress(device.address.uppercase(Locale.US))
                .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
                .setExecuteWrite(execute)
                .build()
            if (ch.trySend(req).isFailure) {
                pendingReplies.remove(requestId)
                sendImmediateError(device, requestId, BluetoothGatt.GATT_FAILURE)
            }
        }
    }

    private fun dispatchRead(device: BluetoothDevice, requestId: Int, offset: Int, handle: Int?) {
        val ch = serverEventChannel
        if (handle == null || ch == null) {
            sendImmediateError(device, requestId, BluetoothGatt.GATT_READ_NOT_PERMITTED)
            return
        }
        pendingReplies[requestId] = PendingReply(device, requestId, offset)
        val req = GattServerRequest.newBuilder()
            .setRequestId(requestId)
            .setRemoteAddress(device.address.uppercase(Locale.US))
            .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
            .setHandle(handle)
            .setOffset(offset)
            .setIsRead(true)
            .build()
        if (ch.trySend(req).isFailure) {
            pendingReplies.remove(requestId)
            sendImmediateError(device, requestId, BluetoothGatt.GATT_FAILURE)
        }
    }

    private fun dispatchWrite(
        device: BluetoothDevice,
        requestId: Int,
        handle: Int?,
        offset: Int,
        value: ByteArray,
        preparedWrite: Boolean,
        responseNeeded: Boolean,
    ) {
        val ch = serverEventChannel
        if (handle == null || ch == null) {
            if (responseNeeded) {
                sendImmediateError(device, requestId, BluetoothGatt.GATT_WRITE_NOT_PERMITTED)
            }
            return
        }
        if (responseNeeded) {
            pendingReplies[requestId] = PendingReply(device, requestId, offset)
        }
        val req = GattServerRequest.newBuilder()
            .setRequestId(requestId)
            .setRemoteAddress(device.address.uppercase(Locale.US))
            .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
            .setHandle(handle)
            .setOffset(offset)
            .setWrite(
                GattServerWrite.newBuilder()
                    .setValue(ByteString.copyFrom(value))
                    .setResponseNeeded(responseNeeded)
                    .setPreparedWrite(preparedWrite)
                    .build(),
            )
            .build()
        if (ch.trySend(req).isFailure && responseNeeded) {
            pendingReplies.remove(requestId)
            sendImmediateError(device, requestId, BluetoothGatt.GATT_FAILURE)
        }
    }

    @SuppressLint("MissingPermission") // Guarded via BluetoothPermissions.hasConnectPermission.
    private fun sendImmediateError(device: BluetoothDevice, requestId: Int, status: Int) {
        if (!BluetoothPermissions.hasConnectPermission(context)) return
        val server = synchronized(serverLock) { gattServer } ?: return
        runCatching { server.sendResponse(device, requestId, status, 0, null) }.onFailure {}
    }

    companion object {
        private val GAP_UUID = UUID.fromString("00001800-0000-1000-8000-00805f9b34fb")
        private val GATT_UUID = UUID.fromString("00001801-0000-1000-8000-00805f9b34fb")
        private const val BT_BASE_SUFFIX = "-0000-1000-8000-00805f9b34fb"

        private fun isSystemManagedService(uuid: UUID): Boolean =
            uuid == GAP_UUID || uuid == GATT_UUID

        private fun deriveCharPermissions(properties: Int, explicit: Int): Int {
            if (explicit != 0) return explicit
            var perms = 0
            if (properties and BluetoothGattCharacteristic.PROPERTY_READ != 0) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_READ
            }
            if (properties and (
                    BluetoothGattCharacteristic.PROPERTY_WRITE or
                        BluetoothGattCharacteristic.PROPERTY_WRITE_NO_RESPONSE
                    ) != 0
            ) {
                perms = perms or BluetoothGattCharacteristic.PERMISSION_WRITE
            }
            return perms
        }

        /** Parses standard BLE AD structures into an Android [AdvertiseData] payload. */
        internal fun parseAdvertiseData(raw: ByteArray): AdvertiseData {
            val builder = AdvertiseData.Builder()
            var offset = 0
            while (offset < raw.size) {
                val len = raw[offset].toInt() and 0xFF
                if (len == 0 || offset + 1 + len > raw.size) break
                val type = raw[offset + 1].toInt() and 0xFF
                val dataStart = offset + 2
                val dataLen = len - 1
                when (type) {
                    0x02, 0x03 -> addUuid16s(builder, raw, dataStart, dataLen)

                    0x06, 0x07 -> addUuid128s(builder, raw, dataStart, dataLen)

                    0x08, 0x09 -> builder.setIncludeDeviceName(true)

                    0x0A -> builder.setIncludeTxPowerLevel(true)

                    0x16 -> if (dataLen >= 2) {
                        val u16 = ((raw[dataStart + 1].toInt() and 0xFF) shl 8) or
                            (raw[dataStart].toInt() and 0xFF)
                        val uuid = ParcelUuid.fromString(
                            "0000%04x$BT_BASE_SUFFIX".format(Locale.US, u16),
                        )
                        builder.addServiceData(
                            uuid,
                            raw.copyOfRange(dataStart + 2, dataStart + dataLen),
                        )
                    }

                    0xFF -> if (dataLen >= 2) {
                        val mfgId = ((raw[dataStart + 1].toInt() and 0xFF) shl 8) or
                            (raw[dataStart].toInt() and 0xFF)
                        builder.addManufacturerData(
                            mfgId,
                            raw.copyOfRange(dataStart + 2, dataStart + dataLen),
                        )
                    }
                }
                offset += 1 + len
            }
            return builder.build()
        }

        private fun addUuid16s(
            builder: AdvertiseData.Builder,
            raw: ByteArray,
            start: Int,
            len: Int,
        ) {
            var pos = 0
            while (pos + 2 <= len) {
                val u16 = ((raw[start + pos + 1].toInt() and 0xFF) shl 8) or
                    (raw[start + pos].toInt() and 0xFF)
                builder.addServiceUuid(
                    ParcelUuid.fromString("0000%04x$BT_BASE_SUFFIX".format(Locale.US, u16)),
                )
                pos += 2
            }
        }

        private fun addUuid128s(
            builder: AdvertiseData.Builder,
            raw: ByteArray,
            start: Int,
            len: Int,
        ) {
            var pos = 0
            while (pos + 16 <= len) {
                val be = ByteArray(16)
                for (i in 0 until 16) {
                    be[i] = raw[start + pos + 15 - i]
                }
                val bb = ByteBuffer.wrap(be).order(ByteOrder.BIG_ENDIAN)
                builder.addServiceUuid(ParcelUuid(UUID(bb.long, bb.long)))
                pos += 16
            }
        }
    }
}
