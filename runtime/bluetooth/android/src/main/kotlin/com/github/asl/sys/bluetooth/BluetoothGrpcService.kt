package com.github.asl.sys.bluetooth

import com.github.asl.proto.bluetooth.AdapterInfo
import com.github.asl.proto.bluetooth.AdvertisingRequest
import com.github.asl.proto.bluetooth.BluetoothHostGrpcKt
import com.github.asl.proto.bluetooth.ClientSignal
import com.github.asl.proto.bluetooth.DiscoveryRequest
import com.github.asl.proto.bluetooth.GattConnRef
import com.github.asl.proto.bluetooth.GattMtuRequest
import com.github.asl.proto.bluetooth.GattMtuResponse
import com.github.asl.proto.bluetooth.GattNotifyRequest
import com.github.asl.proto.bluetooth.GattReadRequest
import com.github.asl.proto.bluetooth.GattReadResponse
import com.github.asl.proto.bluetooth.GattServerRequest
import com.github.asl.proto.bluetooth.GattServerResponse
import com.github.asl.proto.bluetooth.GattSessionInfo
import com.github.asl.proto.bluetooth.GattStatusResponse
import com.github.asl.proto.bluetooth.GattWriteRequest
import com.github.asl.proto.bluetooth.HostEvent
import com.github.asl.proto.bluetooth.IncomingStream
import com.github.asl.proto.bluetooth.ListenRequest
import com.github.asl.proto.bluetooth.PeerRequest
import com.github.asl.proto.bluetooth.SessionRef
import com.github.asl.proto.bluetooth.StreamChunk
import com.github.asl.proto.bluetooth.SyncGattServerRequest
import com.github.asl.proto.bluetooth.UuidList
import com.google.protobuf.Empty
import io.grpc.Status
import io.grpc.StatusException
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.launch

/**
 * gRPC service implementing `asl.bluetooth.BluetoothHost`. Binds every container's resource
 * lifetime (scan leases, GATT connections, advertising sets, GATT server, RFCOMM/L2CAP streams)
 * to its active [session] stream via Kotlin structured concurrency.
 */
internal class BluetoothGrpcService(
    private val adapterSnapshot: () -> AdapterInfo,
    private val createBondFn: (String) -> Boolean,
    private val fetchUuidsFn: suspend (String) -> UuidList,
    private val scanArbiter: ScanArbiter,
    private val gattClient: GattClientManager?,
    private val gattPeripheral: GattPeripheralManager?,
    private val streamBridge: SocketStreamBridge?,
    private val onSessionClosed: (String) -> Unit = {},
) : BluetoothHostGrpcKt.BluetoothHostCoroutineImplBase() {
    private val activeSessions = ConcurrentHashMap<String, Channel<HostEvent>>()

    fun broadcastEvent(event: HostEvent) {
        for (channel in activeSessions.values) {
            channel.trySend(event)
        }
    }

    fun sendToSession(sessionId: String, event: HostEvent) {
        activeSessions[sessionId]?.trySend(event)
    }

    fun activeSessionCount(): Int = activeSessions.size

    override fun session(requests: Flow<ClientSignal>): Flow<HostEvent> = channelFlow {
        var sessionId: String? = null
        val events = Channel<HostEvent>(EVENT_BUFFER_CAPACITY)
        try {
            coroutineScope {
                val sender = launch {
                    for (ev in events) {
                        send(ev)
                    }
                }
                try {
                    requests.collect { signal ->
                        if (signal.kindCase == ClientSignal.KindCase.HELLO && sessionId == null) {
                            val id = signal.hello.sessionId
                            if (id.isBlank()) {
                                throw StatusException(
                                    Status.INVALID_ARGUMENT.withDescription("Empty session_id"),
                                )
                            }
                            sessionId = id
                            activeSessions[id] = events
                            events.trySend(
                                HostEvent.newBuilder().setAdapterChanged(adapterSnapshot()).build(),
                            )
                        }
                    }
                } finally {
                    events.close()
                }
                sender.join()
            }
        } finally {
            val closedId = sessionId
            if (closedId != null) {
                activeSessions.remove(closedId, events)
                cleanupSession(closedId)
            }
            events.close()
        }
    }

    override suspend fun getAdapterInfo(request: SessionRef): AdapterInfo = adapterSnapshot()

    override suspend fun setDiscovery(request: DiscoveryRequest): Empty {
        val ok = scanArbiter.setDiscovery(request.sessionId, request.enabled, request.transportMask)
        if (!ok && request.enabled) {
            throw StatusException(
                Status.FAILED_PRECONDITION.withDescription("Bluetooth discovery unavailable"),
            )
        }
        return Empty.getDefaultInstance()
    }

    override suspend fun createBond(request: PeerRequest): Empty {
        if (!createBondFn(request.peer.address)) {
            throw StatusException(Status.FAILED_PRECONDITION.withDescription("createBond failed"))
        }
        return Empty.getDefaultInstance()
    }

    override suspend fun fetchUuids(request: PeerRequest): UuidList =
        fetchUuidsFn(request.peer.address)

    override suspend fun gattConnect(request: PeerRequest): GattSessionInfo {
        val client = gattClient
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("GATT client unavailable"),
            )
        return try {
            client.connect(request.sessionId, request.peer.address)
        } catch (error: Throwable) {
            throw StatusException(
                Status.UNAVAILABLE
                    .withDescription("GATT connect failed: ${error.message}")
                    .withCause(error),
            )
        }
    }

    override suspend fun gattDisconnect(request: GattConnRef): Empty {
        gattClient?.disconnect(request.sessionId, request.connId)
        return Empty.getDefaultInstance()
    }

    override suspend fun gattRequestMtu(request: GattMtuRequest): GattMtuResponse {
        val client = gattClient
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("GATT client unavailable"),
            )
        return client.requestMtu(request.sessionId, request.connId, request.mtu)
    }

    override suspend fun gattRead(request: GattReadRequest): GattReadResponse {
        val client = gattClient
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("GATT client unavailable"),
            )
        return client.read(request.sessionId, request.connId, request.handle)
    }

    override suspend fun gattWrite(request: GattWriteRequest): GattStatusResponse {
        val client = gattClient
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("GATT client unavailable"),
            )
        val status = client.write(
            request.sessionId,
            request.connId,
            request.handle,
            request.value.toByteArray(),
            request.withoutResponse,
        )
        return GattStatusResponse.newBuilder().setAttStatus(status).build()
    }

    override suspend fun gattSetNotify(request: GattNotifyRequest): GattStatusResponse {
        val client = gattClient
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("GATT client unavailable"),
            )
        val status = client.setNotify(
            request.sessionId,
            request.connId,
            request.valueHandle,
            request.notify,
            request.indicate,
        )
        return GattStatusResponse.newBuilder().setAttStatus(status).build()
    }

    override fun openStream(requests: Flow<StreamChunk>): Flow<StreamChunk> {
        val bridge = streamBridge
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("Stream bridge unavailable"),
            )
        return bridge.openStream(requests)
    }

    override fun listenStream(request: ListenRequest): Flow<IncomingStream> {
        val bridge = streamBridge
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("Stream bridge unavailable"),
            )
        return bridge.listenStream(request)
    }

    override fun acceptStream(requests: Flow<StreamChunk>): Flow<StreamChunk> {
        val bridge = streamBridge
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("Stream bridge unavailable"),
            )
        return bridge.acceptStream(requests)
    }

    override suspend fun setAdvertising(request: AdvertisingRequest): Empty {
        val peripheral = gattPeripheral
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("BLE peripheral unavailable"),
            )
        if (!peripheral.setAdvertising(request) && request.enabled) {
            throw StatusException(
                Status.FAILED_PRECONDITION.withDescription("BLE advertising failed"),
            )
        }
        return Empty.getDefaultInstance()
    }

    override suspend fun syncGattServer(request: SyncGattServerRequest): Empty {
        val peripheral = gattPeripheral
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("BLE peripheral unavailable"),
            )
        if (!peripheral.syncGattServer(request.sessionId, request.database)) {
            throw StatusException(
                Status.FAILED_PRECONDITION.withDescription("GATT server sync failed"),
            )
        }
        return Empty.getDefaultInstance()
    }

    override fun gattServerEvents(requests: Flow<GattServerResponse>): Flow<GattServerRequest> {
        val peripheral = gattPeripheral
            ?: throw StatusException(
                Status.UNIMPLEMENTED.withDescription("BLE peripheral unavailable"),
            )
        return peripheral.serverEvents(requests)
    }

    private fun cleanupSession(sessionId: String) {
        scanArbiter.releaseSession(sessionId)
        gattClient?.releaseSession(sessionId)
        gattPeripheral?.releaseSession(sessionId)
        streamBridge?.releaseSession(sessionId)
        onSessionClosed(sessionId)
    }

    companion object {
        private const val EVENT_BUFFER_CAPACITY = 64
    }
}
