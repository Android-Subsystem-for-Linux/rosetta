package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCharacteristic
import android.bluetooth.BluetoothGattDescriptor
import android.bluetooth.BluetoothGattService
import android.content.Context
import android.util.Log
import com.github.asl.proto.bluetooth.GattCharacteristicInfo
import com.github.asl.proto.bluetooth.GattDatabase
import com.github.asl.proto.bluetooth.GattDescriptorInfo
import com.github.asl.proto.bluetooth.GattDisconnected
import com.github.asl.proto.bluetooth.GattMtuResponse
import com.github.asl.proto.bluetooth.GattNotification
import com.github.asl.proto.bluetooth.GattReadResponse
import com.github.asl.proto.bluetooth.GattServiceInfo
import com.github.asl.proto.bluetooth.GattSessionInfo
import com.github.asl.proto.bluetooth.HostEvent
import com.google.protobuf.ByteString
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.sync.Semaphore
import no.nordicsemi.android.ble.BleManager
import no.nordicsemi.android.ble.exception.BluetoothDisabledException
import no.nordicsemi.android.ble.exception.DeviceDisconnectedException
import no.nordicsemi.android.ble.exception.InvalidRequestException
import no.nordicsemi.android.ble.exception.RequestFailedException
import no.nordicsemi.android.ble.ktx.suspend
import no.nordicsemi.android.ble.observer.ConnectionObserver

/**
 * Bridges guest BLE GATT client sessions to Android [BluetoothGatt] via Nordic's [BleManager]
 * serial request queue and API 29–37 compatibility layer.
 */
internal class GattClientManager(
    private val context: Context,
    private val adapterProvider: () -> BluetoothAdapter?,
    private val onSessionEvent: (sessionId: String, event: HostEvent) -> Unit,
) {
    private val sessions = ConcurrentHashMap<String, ClientConnection>()

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    suspend fun connect(sessionId: String, address: String): GattSessionInfo {
        check(BluetoothPermissions.hasConnectPermission(context)) {
            "BLUETOOTH_CONNECT permission is required for GATT connections"
        }
        val adapter = checkNotNull(adapterProvider()) { "BluetoothAdapter unavailable" }
        val device = adapter.getRemoteDevice(address.uppercase(Locale.US))
        val connId = UUID.randomUUID().toString()
        val conn = ClientConnection(context, sessionId, connId)
        sessions[connId] = conn
        return try {
            conn.connectAndDiscover(device)
        } catch (error: Throwable) {
            sessions.remove(connId, conn)
            conn.closeQuietly()
            throw error
        }
    }

    suspend fun disconnect(sessionId: String, connId: String) {
        val conn = requireConnection(sessionId, connId) ?: return
        sessions.remove(connId, conn)
        conn.disconnectAndClose()
    }

    suspend fun requestMtu(sessionId: String, connId: String, mtu: Int): GattMtuResponse =
        requireConnection(sessionId, connId)?.exchangeMtu(mtu)
            ?: GattMtuResponse.newBuilder()
                .setMtu(DEFAULT_MTU)
                .setAttStatus(ATT_ERR_UNLIKELY)
                .build()

    suspend fun read(sessionId: String, connId: String, handle: Int): GattReadResponse =
        requireConnection(sessionId, connId)?.readHandle(handle)
            ?: GattReadResponse.newBuilder().setAttStatus(ATT_ERR_INVALID_HANDLE).build()

    suspend fun write(
        sessionId: String,
        connId: String,
        handle: Int,
        value: ByteArray,
        withoutResponse: Boolean,
    ): Int = requireConnection(sessionId, connId)?.writeHandle(handle, value, withoutResponse)
        ?: ATT_ERR_INVALID_HANDLE

    suspend fun setNotify(
        sessionId: String,
        connId: String,
        valueHandle: Int,
        notify: Boolean,
        indicate: Boolean,
    ): Int = requireConnection(sessionId, connId)?.configureNotify(valueHandle, notify, indicate)
        ?: ATT_ERR_INVALID_HANDLE

    fun releaseSession(sessionId: String) {
        val owned = sessions.values.filter { it.sessionId == sessionId }
        for (conn in owned) {
            sessions.remove(conn.connId, conn)
            conn.closeQuietly()
        }
    }

    fun close() {
        val all = sessions.values.toList()
        sessions.clear()
        all.forEach { it.closeQuietly() }
    }

    private fun requireConnection(sessionId: String, connId: String): ClientConnection? {
        val conn = sessions[connId] ?: return null
        return if (conn.sessionId == sessionId) conn else null
    }

    private inner class ClientConnection(
        context: Context,
        val sessionId: String,
        val connId: String,
    ) : BleManager(context) {
        private val characteristicsByHandle = ConcurrentHashMap<Int, BluetoothGattCharacteristic>()
        private val descriptorsByHandle = ConcurrentHashMap<Int, BluetoothGattDescriptor>()
        private val writeCmdPermits = Semaphore(WRITE_CMD_WINDOW)

        @Volatile
        private var discoveredDb: GattDatabase = GattDatabase.getDefaultInstance()

        @Volatile
        private var currentMtu: Int = DEFAULT_MTU

        init {
            connectionObserver = object : ConnectionObserver {
                override fun onDeviceConnecting(device: BluetoothDevice) {}

                override fun onDeviceConnected(device: BluetoothDevice) {}

                override fun onDeviceFailedToConnect(device: BluetoothDevice, reason: Int) {}

                override fun onDeviceReady(device: BluetoothDevice) {}

                override fun onDeviceDisconnecting(device: BluetoothDevice) {}

                override fun onDeviceDisconnected(device: BluetoothDevice, reason: Int) {
                    if (sessions.remove(connId, this@ClientConnection)) {
                        val ev = GattDisconnected.newBuilder()
                            .setConnId(connId)
                            .setReason(reason)
                            .build()
                        onSessionEvent(
                            sessionId,
                            HostEvent.newBuilder().setGattDisconnected(ev).build(),
                        )
                    }
                }
            }
        }

        override fun isRequiredServiceSupported(gatt: BluetoothGatt): Boolean {
            characteristicsByHandle.clear()
            descriptorsByHandle.clear()
            discoveredDb = indexServices(gatt.services)
            return true
        }

        override fun onServicesInvalidated() {
            characteristicsByHandle.clear()
            descriptorsByHandle.clear()
        }

        suspend fun connectAndDiscover(device: BluetoothDevice): GattSessionInfo {
            connect(device)
                .useAutoConnect(false)
                .timeout(CONNECT_TIMEOUT_MS)
                .suspend()
            return GattSessionInfo.newBuilder()
                .setConnId(connId)
                .setMtu(currentMtu)
                .setDatabase(discoveredDb)
                .build()
        }

        suspend fun disconnectAndClose() {
            try {
                disconnect().suspend()
            } catch (cancel: CancellationException) {
                closeQuietly()
                throw cancel
            } catch (_: Throwable) {
                // Best-effort graceful disconnect before local GATT close.
            }
            closeQuietly()
        }

        fun closeQuietly() {
            runCatching { disconnect().enqueue() }.onFailure {}
            runCatching { close() }.onFailure {}
        }

        suspend fun exchangeMtu(requested: Int): GattMtuResponse {
            val clamped = requested.coerceIn(DEFAULT_MTU, MAX_MTU)
            return try {
                val negotiated = requestMtu(clamped).suspend()
                currentMtu = negotiated
                GattMtuResponse.newBuilder().setMtu(negotiated).setAttStatus(ATT_SUCCESS).build()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                GattMtuResponse.newBuilder()
                    .setMtu(currentMtu)
                    .setAttStatus(mapExceptionToAttStatus(error))
                    .build()
            }
        }

        suspend fun readHandle(handle: Int): GattReadResponse {
            val ch = characteristicsByHandle[handle]
            val desc = descriptorsByHandle[handle]
            if (ch == null && desc == null) {
                return GattReadResponse.newBuilder().setAttStatus(ATT_ERR_INVALID_HANDLE).build()
            }
            return try {
                val data = if (ch != null) {
                    readCharacteristic(ch).suspend()
                } else {
                    readDescriptor(desc).suspend()
                }
                val bytes = data.value ?: ByteArray(0)
                GattReadResponse.newBuilder()
                    .setValue(ByteString.copyFrom(bytes))
                    .setAttStatus(ATT_SUCCESS)
                    .build()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                GattReadResponse.newBuilder().setAttStatus(mapExceptionToAttStatus(error)).build()
            }
        }

        suspend fun writeHandle(handle: Int, value: ByteArray, withoutResponse: Boolean): Int {
            val ch = characteristicsByHandle[handle]
            val desc = descriptorsByHandle[handle]
            if (ch == null && desc == null) return ATT_ERR_INVALID_HANDLE
            if (ch != null && withoutResponse) {
                return enqueueWriteCommand(ch, value)
            }
            return try {
                if (ch != null) {
                    writeCharacteristic(
                        ch,
                        value,
                        BluetoothGattCharacteristic.WRITE_TYPE_DEFAULT,
                    ).suspend()
                } else {
                    writeDescriptor(desc, value).suspend()
                }
                ATT_SUCCESS
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                mapExceptionToAttStatus(error)
            }
        }

        private suspend fun enqueueWriteCommand(
            characteristic: BluetoothGattCharacteristic,
            value: ByteArray,
        ): Int {
            writeCmdPermits.acquire()
            val released = AtomicBoolean(false)
            val release = { if (released.compareAndSet(false, true)) writeCmdPermits.release() }
            return try {
                writeCharacteristic(
                    characteristic,
                    value,
                    BluetoothGattCharacteristic.WRITE_TYPE_NO_RESPONSE,
                )
                    .fail { _, status ->
                        Log.w(BluetoothTrade.TAG, "BLE WriteCommand failed status=$status")
                    }
                    .invalid { release() }
                    .then { _ -> release() }
                    .enqueue()
                ATT_SUCCESS
            } catch (cancel: CancellationException) {
                release()
                throw cancel
            } catch (error: Throwable) {
                release()
                mapExceptionToAttStatus(error)
            }
        }

        suspend fun configureNotify(valueHandle: Int, notify: Boolean, indicate: Boolean): Int {
            val ch = characteristicsByHandle[valueHandle] ?: return ATT_ERR_INVALID_HANDLE
            return try {
                if (notify) {
                    setNotificationCallback(ch).with { _, data ->
                        emitNotification(
                            valueHandle,
                            data.value ?: ByteArray(0),
                            indication = false,
                        )
                    }
                    enableNotifications(ch).suspend()
                } else if (indicate) {
                    setIndicationCallback(ch).with { _, data ->
                        emitNotification(valueHandle, data.value ?: ByteArray(0), indication = true)
                    }
                    enableIndications(ch).suspend()
                } else {
                    if (ch.properties and BluetoothGattCharacteristic.PROPERTY_INDICATE != 0) {
                        try {
                            disableIndications(ch).suspend()
                        } catch (cancel: CancellationException) {
                            throw cancel
                        } catch (_: Throwable) {
                            // Continue disabling notifications even if indications were inactive.
                        }
                    }
                    if (ch.properties and BluetoothGattCharacteristic.PROPERTY_NOTIFY != 0) {
                        disableNotifications(ch).suspend()
                    }
                }
                ATT_SUCCESS
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (error: Throwable) {
                mapExceptionToAttStatus(error)
            }
        }

        private fun emitNotification(valueHandle: Int, data: ByteArray, indication: Boolean) {
            val ev = GattNotification.newBuilder()
                .setConnId(connId)
                .setValueHandle(valueHandle)
                .setData(ByteString.copyFrom(data))
                .setIndication(indication)
                .build()
            onSessionEvent(sessionId, HostEvent.newBuilder().setGattNotification(ev).build())
        }

        private fun indexServices(services: List<BluetoothGattService>): GattDatabase {
            val db = GattDatabase.newBuilder()
            var nextHandle = 1
            for (svc in services) {
                val startHandle = nextHandle++
                val svcBuilder = GattServiceInfo.newBuilder()
                    .setStartHandle(startHandle)
                    .setUuid(svc.uuid.toString().lowercase(Locale.US))
                    .setPrimary(svc.type == BluetoothGattService.SERVICE_TYPE_PRIMARY)
                    .setInstanceId(svc.instanceId)

                for (ch in svc.characteristics.orEmpty()) {
                    val declHandle = nextHandle++
                    val valHandle = nextHandle++
                    characteristicsByHandle[valHandle] = ch

                    val chBuilder = GattCharacteristicInfo.newBuilder()
                        .setDeclarationHandle(declHandle)
                        .setValueHandle(valHandle)
                        .setUuid(ch.uuid.toString().lowercase(Locale.US))
                        .setProperties(ch.properties)
                        .setPermissions(ch.permissions)
                        .setInstanceId(ch.instanceId)

                    for (desc in ch.descriptors.orEmpty()) {
                        val descHandle = nextHandle++
                        descriptorsByHandle[descHandle] = desc
                        chBuilder.addDescriptors(
                            GattDescriptorInfo.newBuilder()
                                .setHandle(descHandle)
                                .setUuid(desc.uuid.toString().lowercase(Locale.US))
                                .setPermissions(desc.permissions)
                                .build(),
                        )
                    }
                    svcBuilder.addCharacteristics(chBuilder.build())
                }
                svcBuilder.setEndHandle(nextHandle - 1)
                db.addServices(svcBuilder.build())
            }
            return db.build()
        }
    }

    companion object {
        internal const val ATT_SUCCESS = 0x00
        internal const val ATT_ERR_INVALID_HANDLE = 0x01
        internal const val ATT_ERR_AUTHORIZATION = 0x08
        internal const val ATT_ERR_UNLIKELY = 0x0E

        private const val DEFAULT_MTU = 23
        private const val MAX_MTU = 517
        private const val CONNECT_TIMEOUT_MS = 15_000L
        private const val WRITE_CMD_WINDOW = 16

        internal fun mapExceptionToAttStatus(error: Throwable): Int = when (error) {
            is SecurityException -> {
                Log.w(BluetoothTrade.TAG, "Protected GATT operation blocked by Android", error)
                ATT_ERR_AUTHORIZATION
            }

            is RequestFailedException -> {
                val st = error.status
                if (st in 1..0xFF) st else ATT_ERR_UNLIKELY
            }

            is BluetoothDisabledException,
            is DeviceDisconnectedException,
            is InvalidRequestException,
            -> ATT_ERR_UNLIKELY

            else -> {
                Log.w(BluetoothTrade.TAG, "GATT operation failed", error)
                ATT_ERR_UNLIKELY
            }
        }
    }
}
