package com.github.asl.sys.bluetooth

import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothManager
import android.content.Context
import com.github.asl.sys.bluetooth.bindings.NativeGattDatabase
import com.github.asl.sys.bluetooth.bindings.NativeGattServerRequest
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap

/**
 * Coordinates the single local BLE GATT Server exposed per Android app UID, binding ownership
 * exclusively to one container session at a time until that session releases or disconnects.
 */
internal class GattPeripheralManager(
    private val backend: Backend,
    onCentralConnection: (
        sessionId: String,
        address: String,
        addressType: UByte,
        connected: Boolean,
    ) -> Unit,
    private val onServerRequest: (sessionId: String, request: NativeGattServerRequest) -> Unit,
) {
    constructor(
        context: Context,
        managerProvider: () -> BluetoothManager?,
        onCentralConnection: (
            sessionId: String,
            address: String,
            addressType: UByte,
            connected: Boolean,
        ) -> Unit,
        onServerRequest: (sessionId: String, request: NativeGattServerRequest) -> Unit,
    ) : this(
        AndroidGattServerBackend(context, managerProvider),
        onCentralConnection,
        onServerRequest,
    )

    interface Backend {
        fun openServer(callbacks: ServerCallbacks): ServerHandle?
    }

    interface ServerHandle {
        fun syncServices(database: NativeGattDatabase): Boolean

        fun sendResponse(
            remoteAddress: String,
            requestId: Int,
            status: Int,
            offset: Int,
            value: ByteArray?,
        )

        fun notifyCharacteristic(
            remoteAddress: String?,
            valueHandle: Int,
            indication: Boolean,
            value: ByteArray,
        )

        fun close()
    }

    data class WriteRequest(
        val address: String,
        val addressType: UByte,
        val requestId: Int,
        val handle: Int?,
        val offset: Int,
        val value: ByteArray,
        val preparedWrite: Boolean,
        val responseNeeded: Boolean,
    ) {
        override fun equals(other: Any?): Boolean {
            if (this === other) return true
            if (other !is WriteRequest) return false
            return address == other.address &&
                addressType == other.addressType &&
                requestId == other.requestId &&
                handle == other.handle &&
                offset == other.offset &&
                value.contentEquals(other.value) &&
                preparedWrite == other.preparedWrite &&
                responseNeeded == other.responseNeeded
        }

        override fun hashCode(): Int {
            var result = address.hashCode()
            result = 31 * result + addressType.hashCode()
            result = 31 * result + requestId
            result = 31 * result + (handle ?: 0)
            result = 31 * result + offset
            result = 31 * result + value.contentHashCode()
            result = 31 * result + preparedWrite.hashCode()
            result = 31 * result + responseNeeded.hashCode()
            return result
        }
    }

    interface ServerCallbacks {
        fun onCentralConnectionChanged(address: String, addressType: UByte, connected: Boolean)

        fun onReadRequest(
            address: String,
            addressType: UByte,
            requestId: Int,
            offset: Int,
            handle: Int?,
        )

        fun onWriteRequest(request: WriteRequest)

        fun onExecuteWrite(address: String, addressType: UByte, requestId: Int, execute: Boolean)
    }

    private data class PendingReply(val remoteAddress: String, val requestId: Int, val offset: Int)

    private val serverLock = Any()
    private var activeServer: ServerHandle? = null
    private var serverOwnerSession: String? = null
    private val pendingReplies = ConcurrentHashMap<Int, PendingReply>()

    fun syncGattServer(sessionId: String, database: NativeGattDatabase) {
        require(sessionId.isNotBlank()) { "Empty session_id in SyncGattServer" }
        synchronized(serverLock) {
            val currentOwner = serverOwnerSession
            check(currentOwner == null || currentOwner == sessionId) {
                "GATT server is owned by session $currentOwner; " +
                    "rejecting sync from session $sessionId"
            }
            val openedFresh = activeServer == null
            val server = activeServer ?: backend.openServer(serverCallbacks)?.also {
                activeServer = it
            } ?: error("GATT server unavailable for session $sessionId")
            serverOwnerSession = sessionId
            if (!server.syncServices(database)) {
                if (openedFresh) closeGattServerLocked()
                error("GATT server sync failed for session $sessionId")
            }
        }
    }

    fun handleReply(sessionId: String, requestId: Int, attStatus: Int, value: ByteArray) {
        val server = ownedServer(sessionId) ?: return
        val pending = pendingReplies.remove(requestId) ?: return
        runCatching {
            server.sendResponse(
                pending.remoteAddress,
                pending.requestId,
                attStatus,
                pending.offset,
                value,
            )
        }.onFailure {}
    }

    fun handleNotify(
        sessionId: String,
        remoteAddress: String,
        valueHandle: Int,
        value: ByteArray,
        indication: Boolean,
    ) {
        val server = ownedServer(sessionId) ?: return
        val target = remoteAddress.takeIf { it.isNotEmpty() }?.uppercase(Locale.US)
        runCatching {
            server.notifyCharacteristic(
                remoteAddress = target,
                valueHandle = valueHandle,
                indication = indication,
                value = value,
            )
        }.onFailure {}
    }

    fun releaseSession(sessionId: String) = synchronized(serverLock) {
        if (serverOwnerSession == sessionId) closeGattServerLocked()
    }

    fun close() = synchronized(serverLock) { closeGattServerLocked() }

    private fun closeGattServerLocked() {
        serverOwnerSession = null
        pendingReplies.clear()
        val server = activeServer
        activeServer = null
        runCatching { server?.close() }.onFailure {}
    }

    private fun ownedServer(sessionId: String): ServerHandle? = synchronized(serverLock) {
        if (serverOwnerSession == sessionId) activeServer else null
    }

    private val serverCallbacks = object : ServerCallbacks {
        override fun onCentralConnectionChanged(
            address: String,
            addressType: UByte,
            connected: Boolean,
        ) {
            val owner = synchronized(serverLock) { serverOwnerSession } ?: return
            onCentralConnection(owner, address, addressType, connected)
        }

        override fun onReadRequest(
            address: String,
            addressType: UByte,
            requestId: Int,
            offset: Int,
            handle: Int?,
        ) {
            if (handle == null) {
                sendImmediateError(address, requestId, GATT_READ_NOT_PERMITTED)
                return
            }
            dispatchRequest(
                address = address,
                requestId = requestId,
                offset = offset,
                responseNeeded = true,
                unavailableStatus = GATT_READ_NOT_PERMITTED,
                req = NativeGattServerRequest(
                    requestId = requestId.toUInt(),
                    remoteAddress = address,
                    remoteAddressType = addressType,
                    handle = handle.toUInt(),
                    offset = offset.toUInt(),
                    opKind = OP_READ,
                    value = ByteArray(0),
                    responseNeeded = true,
                    preparedWrite = false,
                    executeCommit = false,
                ),
            )
        }

        override fun onWriteRequest(request: WriteRequest) {
            val handle = request.handle
            if (handle == null) {
                if (request.responseNeeded) {
                    sendImmediateError(request.address, request.requestId, GATT_WRITE_NOT_PERMITTED)
                }
                return
            }
            dispatchRequest(
                address = request.address,
                requestId = request.requestId,
                offset = request.offset,
                responseNeeded = request.responseNeeded,
                unavailableStatus = GATT_WRITE_NOT_PERMITTED,
                req = NativeGattServerRequest(
                    requestId = request.requestId.toUInt(),
                    remoteAddress = request.address,
                    remoteAddressType = request.addressType,
                    handle = handle.toUInt(),
                    offset = request.offset.toUInt(),
                    opKind = OP_WRITE,
                    value = request.value,
                    responseNeeded = request.responseNeeded,
                    preparedWrite = request.preparedWrite,
                    executeCommit = false,
                ),
            )
        }

        override fun onExecuteWrite(
            address: String,
            addressType: UByte,
            requestId: Int,
            execute: Boolean,
        ) = dispatchRequest(
            address = address,
            requestId = requestId,
            offset = 0,
            responseNeeded = true,
            unavailableStatus = GATT_FAILURE,
            req = NativeGattServerRequest(
                requestId = requestId.toUInt(),
                remoteAddress = address,
                remoteAddressType = addressType,
                handle = 0u,
                offset = 0u,
                opKind = OP_EXECUTE_WRITE,
                value = ByteArray(0),
                responseNeeded = true,
                preparedWrite = false,
                executeCommit = execute,
            ),
        )
    }

    private fun dispatchRequest(
        address: String,
        requestId: Int,
        offset: Int,
        responseNeeded: Boolean,
        unavailableStatus: Int,
        req: NativeGattServerRequest,
    ) {
        val owner = synchronized(serverLock) { serverOwnerSession }
        if (owner == null) {
            if (responseNeeded) sendImmediateError(address, requestId, unavailableStatus)
            return
        }
        if (responseNeeded) {
            pendingReplies[requestId] = PendingReply(address, requestId, offset)
        }
        onServerRequest(owner, req)
    }

    private fun sendImmediateError(address: String, requestId: Int, status: Int) {
        val server = synchronized(serverLock) { activeServer } ?: return
        runCatching { server.sendResponse(address, requestId, status, 0, null) }.onFailure {}
    }

    private companion object {
        const val OP_READ: UByte = 0u
        const val OP_WRITE: UByte = 1u
        const val OP_EXECUTE_WRITE: UByte = 2u
        const val GATT_READ_NOT_PERMITTED = BluetoothGatt.GATT_READ_NOT_PERMITTED
        const val GATT_WRITE_NOT_PERMITTED = BluetoothGatt.GATT_WRITE_NOT_PERMITTED
        const val GATT_FAILURE = BluetoothGatt.GATT_FAILURE
    }
}
