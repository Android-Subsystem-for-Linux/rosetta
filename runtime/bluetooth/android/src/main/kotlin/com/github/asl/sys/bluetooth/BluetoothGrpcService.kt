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
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.selects.select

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
    private val bleAdvertising: BleAdvertisingManager?,
    private val gattPeripheral: GattPeripheralManager?,
    private val streamBridge: SocketStreamBridge?,
    private val onSessionClosed: (String) -> Unit = {},
    private val onIdleStateChanged: () -> Unit = {},
) : BluetoothHostGrpcKt.BluetoothHostCoroutineImplBase() {
    private class SessionChannels {
        val critical = Channel<HostEvent>(CRITICAL_BUFFER_CAPACITY)
        val scans = Channel<HostEvent>(
            capacity = SCAN_BUFFER_CAPACITY,
            onBufferOverflow = BufferOverflow.DROP_OLDEST,
        )

        fun offer(event: HostEvent) {
            val target = if (event.kindCase == HostEvent.KindCase.DEVICE_FOUND) scans else critical
            target.trySend(event)
        }

        fun close() {
            critical.close()
            scans.close()
        }
    }

    private val activeSessions = ConcurrentHashMap<String, SessionChannels>()

    fun broadcastEvent(event: HostEvent) = activeSessions.values.forEach { it.offer(event) }

    fun sendToSession(sessionId: String, event: HostEvent) {
        activeSessions[sessionId]?.offer(event)
    }

    fun activeSessionCount(): Int = activeSessions.size

    override fun session(requests: Flow<ClientSignal>): Flow<HostEvent> = channelFlow {
        var sessionId: String? = null
        val events = SessionChannels()
        try {
            coroutineScope {
                val sender = launch { drainEvents(events, ::send) }
                try {
                    requests.collect { signal ->
                        if (signal.kindCase == ClientSignal.KindCase.HELLO && sessionId == null) {
                            val id = signal.hello.sessionId
                            if (id.isBlank()) {
                                throw statusError(Status.INVALID_ARGUMENT, "Empty session_id")
                            }
                            sessionId = id
                            activeSessions[id] = events
                            onIdleStateChanged()
                            events.offer(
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
            sessionId?.let { closedId ->
                activeSessions.remove(closedId, events)
                cleanupSession(closedId)
                onIdleStateChanged()
            }
            events.close()
        }
    }

    private suspend fun drainEvents(channels: SessionChannels, emit: suspend (HostEvent) -> Unit) {
        var criticalOpen = true
        var scansOpen = true
        while (criticalOpen || scansOpen) {
            if (criticalOpen) {
                val immediate = channels.critical.tryReceive()
                if (immediate.isSuccess) {
                    emit(immediate.getOrThrow())
                    continue
                }
                if (immediate.isClosed) criticalOpen = false
            }
            if (!criticalOpen && !scansOpen) break
            val next = select<HostEvent?> {
                if (criticalOpen) {
                    channels.critical.onReceiveCatching { result ->
                        if (result.isClosed) criticalOpen = false
                        result.getOrNull()
                    }
                }
                if (scansOpen) {
                    channels.scans.onReceiveCatching { result ->
                        if (result.isClosed) scansOpen = false
                        result.getOrNull()
                    }
                }
            }
            if (next != null) emit(next)
        }
    }

    override suspend fun getAdapterInfo(request: SessionRef): AdapterInfo = adapterSnapshot()

    override suspend fun setDiscovery(request: DiscoveryRequest): Empty = requireOk(
        scanArbiter.setDiscovery(request.sessionId, request.enabled, request.transportMask) ||
            !request.enabled,
        "Bluetooth discovery unavailable",
    )

    override suspend fun createBond(request: PeerRequest): Empty =
        requireOk(createBondFn(request.peer.address), "createBond failed")

    override suspend fun fetchUuids(request: PeerRequest): UuidList =
        fetchUuidsFn(request.peer.address)

    override suspend fun gattConnect(request: PeerRequest): GattSessionInfo {
        val client = requireClient()
        return try {
            client.connect(request.sessionId, request.peer.address)
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (error: Throwable) {
            throw statusError(Status.UNAVAILABLE, "GATT connect failed: ${error.message}", error)
        }
    }

    override suspend fun gattDisconnect(request: GattConnRef): Empty {
        gattClient?.disconnect(request.sessionId, request.connId)
        return Empty.getDefaultInstance()
    }

    override suspend fun gattRequestMtu(request: GattMtuRequest): GattMtuResponse =
        requireClient().requestMtu(request.sessionId, request.connId, request.mtu)

    override suspend fun gattRead(request: GattReadRequest): GattReadResponse =
        requireClient().read(request.sessionId, request.connId, request.handle)

    override suspend fun gattWrite(request: GattWriteRequest): GattStatusResponse = with(request) {
        val bytes = value.toByteArray()
        attStatus(requireClient().write(sessionId, connId, handle, bytes, withoutResponse))
    }

    override suspend fun gattSetNotify(request: GattNotifyRequest): GattStatusResponse =
        with(request) {
            attStatus(requireClient().setNotify(sessionId, connId, valueHandle, notify, indicate))
        }

    override fun openStream(requests: Flow<StreamChunk>): Flow<StreamChunk> =
        requireBridge().openStream(requests)

    override fun listenStream(request: ListenRequest): Flow<IncomingStream> =
        requireBridge().listenStream(request)

    override fun acceptStream(requests: Flow<StreamChunk>): Flow<StreamChunk> =
        requireBridge().acceptStream(requests)

    override suspend fun setAdvertising(request: AdvertisingRequest): Empty = requireOk(
        requireAdvertising().setAdvertising(request) || !request.enabled,
        "BLE advertising failed",
    )

    override suspend fun syncGattServer(request: SyncGattServerRequest): Empty {
        requirePeripheral().syncGattServer(request.sessionId, request.database)
        return Empty.getDefaultInstance()
    }

    override fun gattServerEvents(requests: Flow<GattServerResponse>): Flow<GattServerRequest> =
        requirePeripheral().serverEvents(requests)

    private fun requireClient(): GattClientManager =
        gattClient ?: throw statusError(Status.UNIMPLEMENTED, "GATT client unavailable")

    private fun requireAdvertising(): BleAdvertisingManager =
        bleAdvertising ?: throw statusError(Status.UNIMPLEMENTED, "BLE advertising unavailable")

    private fun requirePeripheral(): GattPeripheralManager =
        gattPeripheral ?: throw statusError(Status.UNIMPLEMENTED, "BLE peripheral unavailable")

    private fun requireBridge(): SocketStreamBridge =
        streamBridge ?: throw statusError(Status.UNIMPLEMENTED, "Stream bridge unavailable")

    private fun requireOk(ok: Boolean, description: String): Empty {
        if (!ok) throw statusError(Status.FAILED_PRECONDITION, description)
        return Empty.getDefaultInstance()
    }

    private fun attStatus(status: Int): GattStatusResponse =
        GattStatusResponse.newBuilder().setAttStatus(status).build()

    private fun statusError(
        status: Status,
        description: String,
        cause: Throwable? = null,
    ): StatusException = StatusException(
        status.withDescription(description).let { if (cause != null) it.withCause(cause) else it },
    )

    private fun cleanupSession(sessionId: String) {
        scanArbiter.releaseSession(sessionId)
        gattClient?.releaseSession(sessionId)
        bleAdvertising?.releaseSession(sessionId)
        gattPeripheral?.releaseSession(sessionId)
        streamBridge?.releaseSession(sessionId)
        onSessionClosed(sessionId)
    }

    companion object {
        private const val CRITICAL_BUFFER_CAPACITY = 512
        private const val SCAN_BUFFER_CAPACITY = 128
    }
}
