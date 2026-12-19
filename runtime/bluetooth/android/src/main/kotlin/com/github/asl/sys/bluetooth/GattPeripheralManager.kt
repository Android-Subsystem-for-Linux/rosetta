package com.github.asl.sys.bluetooth

import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothManager
import android.content.Context
import com.github.asl.proto.bluetooth.AddressType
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
import io.grpc.Status
import io.grpc.StatusException
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.launch

/**
 * Coordinates the single local BLE GATT Server exposed per Android app UID, binding ownership
 * exclusively to one container session at a time until that session releases or disconnects.
 */
internal class GattPeripheralManager(
    private val backend: Backend,
    onSessionEvent: (sessionId: String, event: HostEvent) -> Unit,
) {
    constructor(
        context: Context,
        managerProvider: () -> BluetoothManager?,
        onSessionEvent: (sessionId: String, event: HostEvent) -> Unit,
    ) : this(AndroidGattServerBackend(context, managerProvider), onSessionEvent)

    interface Backend {
        fun openServer(callbacks: ServerCallbacks): ServerHandle?
    }

    interface ServerHandle {
        fun syncServices(database: GattDatabase): Boolean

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
        val addressType: AddressType,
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
        fun onCentralConnectionChanged(
            address: String,
            addressType: AddressType,
            connected: Boolean,
        )

        fun onReadRequest(
            address: String,
            addressType: AddressType,
            requestId: Int,
            offset: Int,
            handle: Int?,
        )

        fun onWriteRequest(request: WriteRequest)

        fun onExecuteWrite(
            address: String,
            addressType: AddressType,
            requestId: Int,
            execute: Boolean,
        )
    }

    private data class PendingReply(val remoteAddress: String, val requestId: Int, val offset: Int)

    private val serverLock = Any()
    private var activeServer: ServerHandle? = null
    private var serverOwnerSession: String? = null
    private var serverEventChannel: Channel<GattServerRequest>? = null
    private val pendingReplies = ConcurrentHashMap<Int, PendingReply>()

    fun syncGattServer(sessionId: String, database: GattDatabase) {
        if (sessionId.isBlank()) {
            throw statusError(Status.INVALID_ARGUMENT, "Empty session_id in SyncGattServer")
        }
        synchronized(serverLock) {
            val currentOwner = serverOwnerSession
            if (currentOwner != null && currentOwner != sessionId) {
                throw statusError(
                    Status.FAILED_PRECONDITION,
                    "GATT server is owned by session $currentOwner; " +
                        "rejecting sync from session $sessionId",
                )
            }
            val openedFresh = activeServer == null
            val server = activeServer ?: backend.openServer(serverCallbacks)?.also {
                activeServer = it
            } ?: throw statusError(
                Status.FAILED_PRECONDITION,
                "GATT server unavailable for session $sessionId",
            )
            serverOwnerSession = sessionId
            if (!server.syncServices(database)) {
                if (openedFresh) closeGattServerLocked()
                throw statusError(
                    Status.FAILED_PRECONDITION,
                    "GATT server sync failed for session $sessionId",
                )
            }
        }
    }

    fun serverEvents(responses: Flow<GattServerResponse>): Flow<GattServerRequest> = channelFlow {
        val outgoing = Channel<GattServerRequest>(Channel.BUFFERED)
        try {
            coroutineScope {
                val collector = launch {
                    var registeredSession: String? = null
                    try {
                        responses.collect { resp ->
                            if (registeredSession == null) {
                                registeredSession = registerEventStream(resp, outgoing)
                                return@collect
                            }
                            dispatchClientResponse(registeredSession, resp)
                        }
                    } finally {
                        outgoing.close()
                    }
                }
                for (req in outgoing) {
                    send(req)
                }
                collector.cancel()
            }
        } finally {
            synchronized(serverLock) {
                if (serverEventChannel === outgoing) {
                    serverEventChannel = null
                }
            }
            outgoing.close()
        }
    }

    fun releaseSession(sessionId: String) = synchronized(serverLock) {
        if (serverOwnerSession == sessionId) closeGattServerLocked()
    }

    fun close() = synchronized(serverLock) { closeGattServerLocked() }

    private fun registerEventStream(
        firstMessage: GattServerResponse,
        outgoing: Channel<GattServerRequest>,
    ): String {
        if (firstMessage.kindCase != GattServerResponse.KindCase.REGISTER) {
            throw statusError(
                Status.FAILED_PRECONDITION,
                "First GattServerEvents message must be REGISTER, got ${firstMessage.kindCase}",
            )
        }
        val sessionId = firstMessage.register.sessionId
        if (sessionId.isBlank()) {
            throw statusError(Status.INVALID_ARGUMENT, "Empty session_id in REGISTER")
        }
        synchronized(serverLock) {
            val owner = serverOwnerSession
            if (owner == null || owner != sessionId) {
                throw statusError(
                    Status.PERMISSION_DENIED,
                    "GATT server is owned by session ${owner ?: "<none>"}; " +
                        "rejecting event stream from session $sessionId",
                )
            }
            serverEventChannel?.close()
            serverEventChannel = outgoing
        }
        return sessionId
    }

    private fun dispatchClientResponse(sessionId: String, resp: GattServerResponse) {
        when (resp.kindCase) {
            GattServerResponse.KindCase.REPLY -> handleReply(sessionId, resp.reply)

            GattServerResponse.KindCase.NOTIFY -> handleNotify(sessionId, resp.notify)

            GattServerResponse.KindCase.REGISTER -> {
                val requested = resp.register.sessionId
                if (requested != sessionId) {
                    throw statusError(
                        Status.PERMISSION_DENIED,
                        "GattServerEvents stream belongs to session $sessionId; " +
                            "rejecting re-register for $requested",
                    )
                }
            }

            else -> Unit
        }
    }

    private fun closeGattServerLocked() {
        serverOwnerSession = null
        serverEventChannel?.close()
        serverEventChannel = null
        pendingReplies.clear()
        val server = activeServer
        activeServer = null
        runCatching { server?.close() }.onFailure {}
    }

    private fun ownedServer(sessionId: String): ServerHandle? = synchronized(serverLock) {
        if (serverOwnerSession == sessionId) activeServer else null
    }

    private fun handleReply(sessionId: String, reply: GattServerReply) {
        val server = ownedServer(sessionId) ?: return
        val pending = pendingReplies.remove(reply.requestId) ?: return
        runCatching {
            server.sendResponse(
                pending.remoteAddress,
                pending.requestId,
                reply.attStatus,
                pending.offset,
                reply.value.toByteArray(),
            )
        }.onFailure {}
    }

    private fun handleNotify(sessionId: String, notify: GattServerNotify) {
        val server = ownedServer(sessionId) ?: return
        val target = notify.remoteAddress.takeIf { it.isNotEmpty() }?.uppercase(Locale.US)
        runCatching {
            server.notifyCharacteristic(
                remoteAddress = target,
                valueHandle = notify.valueHandle,
                indication = notify.indication,
                value = notify.value.toByteArray(),
            )
        }.onFailure {}
    }

    private val serverCallbacks = object : ServerCallbacks {
        override fun onCentralConnectionChanged(
            address: String,
            addressType: AddressType,
            connected: Boolean,
        ) {
            val owner = synchronized(serverLock) { serverOwnerSession } ?: return
            val event = if (connected) {
                val ev = PeripheralConnected.newBuilder()
                    .setAddress(address)
                    .setAddressType(addressType)
                    .setMtu(DEFAULT_MTU)
                HostEvent.newBuilder().setPeripheralConnected(ev).build()
            } else {
                val ev = PeripheralDisconnected.newBuilder()
                    .setAddress(address)
                    .setAddressType(addressType)
                HostEvent.newBuilder().setPeripheralDisconnected(ev).build()
            }
            onSessionEvent(owner, event)
        }

        override fun onReadRequest(
            address: String,
            addressType: AddressType,
            requestId: Int,
            offset: Int,
            handle: Int?,
        ) {
            if (handle == null) {
                sendImmediateError(address, requestId, GATT_READ_NOT_PERMITTED)
                return
            }
            enqueueRequest(address, addressType, requestId, offset, true, GATT_READ_NOT_PERMITTED) {
                setHandle(handle).setOffset(offset).setIsRead(true)
            }
        }

        override fun onWriteRequest(request: WriteRequest) {
            val handle = request.handle
            if (handle == null) {
                if (request.responseNeeded) {
                    sendImmediateError(request.address, request.requestId, GATT_WRITE_NOT_PERMITTED)
                }
                return
            }
            val write = GattServerWrite.newBuilder()
                .setValue(ByteString.copyFrom(request.value))
                .setResponseNeeded(request.responseNeeded)
                .setPreparedWrite(request.preparedWrite)
            enqueueRequest(
                request.address,
                request.addressType,
                request.requestId,
                request.offset,
                request.responseNeeded,
                GATT_WRITE_NOT_PERMITTED,
            ) {
                setHandle(handle).setOffset(request.offset).setWrite(write)
            }
        }

        override fun onExecuteWrite(
            address: String,
            addressType: AddressType,
            requestId: Int,
            execute: Boolean,
        ) = enqueueRequest(address, addressType, requestId, 0, true, GATT_FAILURE) {
            setExecuteWrite(execute)
        }
    }

    private fun enqueueRequest(
        address: String,
        addressType: AddressType,
        requestId: Int,
        offset: Int,
        responseNeeded: Boolean,
        unavailableStatus: Int,
        populate: GattServerRequest.Builder.() -> GattServerRequest.Builder,
    ) {
        val ch = synchronized(serverLock) { serverEventChannel }
        if (ch == null) {
            if (responseNeeded) sendImmediateError(address, requestId, unavailableStatus)
            return
        }
        if (responseNeeded) {
            pendingReplies[requestId] = PendingReply(address, requestId, offset)
        }
        val req = GattServerRequest.newBuilder()
            .setRequestId(requestId)
            .setRemoteAddress(address)
            .setRemoteAddressType(addressType)
            .populate()
            .build()
        if (ch.trySend(req).isFailure && responseNeeded) {
            pendingReplies.remove(requestId)
            sendImmediateError(address, requestId, GATT_FAILURE)
        }
    }

    private fun sendImmediateError(address: String, requestId: Int, status: Int) {
        val server = synchronized(serverLock) { activeServer } ?: return
        runCatching { server.sendResponse(address, requestId, status, 0, null) }.onFailure {}
    }

    private companion object {
        const val DEFAULT_MTU = 23
        const val GATT_READ_NOT_PERMITTED = BluetoothGatt.GATT_READ_NOT_PERMITTED
        const val GATT_WRITE_NOT_PERMITTED = BluetoothGatt.GATT_WRITE_NOT_PERMITTED
        const val GATT_FAILURE = BluetoothGatt.GATT_FAILURE

        fun statusError(status: Status, description: String): StatusException =
            StatusException(status.withDescription(description))
    }
}
