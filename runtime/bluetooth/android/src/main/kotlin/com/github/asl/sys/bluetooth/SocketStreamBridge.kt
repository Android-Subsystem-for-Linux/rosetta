package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothServerSocket
import android.bluetooth.BluetoothSocket
import android.content.Context
import com.github.asl.proto.bluetooth.IncomingConnection
import com.github.asl.proto.bluetooth.IncomingStream
import com.github.asl.proto.bluetooth.ListenRequest
import com.github.asl.proto.bluetooth.ListenerReady
import com.github.asl.proto.bluetooth.StreamChunk
import com.github.asl.proto.bluetooth.StreamOpenHeader
import com.github.asl.proto.bluetooth.StreamReady
import com.github.asl.proto.bluetooth.StreamTransport
import com.google.protobuf.ByteString
import io.grpc.Status
import io.grpc.StatusException
import java.io.IOException
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.ProducerScope
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Bridges Android [BluetoothSocket] / [BluetoothServerSocket] (Classic RFCOMM and BLE L2CAP CoC
 * on API 29+) directly onto gRPC bidirectional streaming flows without socketpair FD handoff.
 */
internal class SocketStreamBridge(
    private val context: Context,
    private val adapterProvider: () -> BluetoothAdapter?,
) {
    private data class PendingSocket(val sessionId: String, val socket: BluetoothSocket)

    private val pendingAccepted = ConcurrentHashMap<String, PendingSocket>()
    private val activeListeners = ConcurrentHashMap<String, MutableSet<BluetoothServerSocket>>()
    private val activeSockets = ConcurrentHashMap<String, MutableSet<BluetoothSocket>>()

    fun openStream(requests: Flow<StreamChunk>): Flow<StreamChunk> = channelFlow {
        var openedSocket: BluetoothSocket? = null
        var ownerSession: String? = null
        try {
            coroutineScope {
                var rxJob: Job? = null
                rxJob = launch {
                    try {
                        requests.collect { chunk ->
                            when (chunk.kindCase) {
                                StreamChunk.KindCase.OPEN -> {
                                    if (openedSocket != null) {
                                        throw StatusException(
                                            Status.INVALID_ARGUMENT.withDescription(
                                                "Duplicate open header",
                                            ),
                                        )
                                    }
                                    val hdr = chunk.open
                                    ownerSession = hdr.sessionId
                                    val sock = withContext(Dispatchers.IO) { connectSocket(hdr) }
                                    openedSocket = sock
                                    trackSocket(hdr.sessionId, sock)
                                    send(buildReadyChunk(sock, hdr.psm))
                                    launch(Dispatchers.IO) {
                                        try {
                                            pumpIncoming(sock, this@channelFlow)
                                        } finally {
                                            rxJob?.cancel()
                                        }
                                    }
                                }

                                StreamChunk.KindCase.DATA -> {
                                    val sock = openedSocket
                                        ?: throw StatusException(
                                            Status.FAILED_PRECONDITION.withDescription(
                                                "Missing open header",
                                            ),
                                        )
                                    val bytes = chunk.data.toByteArray()
                                    if (bytes.isNotEmpty()) {
                                        withContext(Dispatchers.IO) {
                                            sock.outputStream.write(bytes)
                                            sock.outputStream.flush()
                                        }
                                    }
                                }

                                else -> Unit
                            }
                        }
                    } finally {
                        runCatching { openedSocket?.close() }.onFailure {}
                    }
                }
            }
        } finally {
            openedSocket?.let { sock ->
                ownerSession?.let { untrackSocket(it, sock) }
                runCatching { sock.close() }.onFailure {}
                Unit
            }
        }
    }

    @SuppressLint("MissingPermission") // Checked via BluetoothPermissions.hasConnectPermission.
    fun listenStream(request: ListenRequest): Flow<IncomingStream> = flow {
        requireConnectPermission()
        val adapter = requireAdapter()
        val server = withContext(Dispatchers.IO) {
            when (request.transport) {
                StreamTransport.STREAM_TRANSPORT_L2CAP_LE -> {
                    if (request.secure) {
                        adapter.listenUsingL2capChannel()
                    } else {
                        adapter.listenUsingInsecureL2capChannel()
                    }
                }

                StreamTransport.STREAM_TRANSPORT_RFCOMM,
                StreamTransport.UNRECOGNIZED,
                null,
                -> {
                    val uuid = UUID.fromString(request.uuid.ifBlank { SPP_UUID })
                    val name = request.serviceName.ifBlank { "ASL Serial" }
                    if (request.secure) {
                        adapter.listenUsingRfcommWithServiceRecord(name, uuid)
                    } else {
                        adapter.listenUsingInsecureRfcommWithServiceRecord(name, uuid)
                    }
                }
            }
        }
        val listenerSet = activeListeners.computeIfAbsent(request.sessionId) {
            ConcurrentHashMap.newKeySet()
        }
        listenerSet.add(server)
        try {
            val assignedPsm = if (request.transport == StreamTransport.STREAM_TRANSPORT_L2CAP_LE) {
                server.psm
            } else {
                0
            }
            emit(
                IncomingStream.newBuilder()
                    .setReady(ListenerReady.newBuilder().setPsm(assignedPsm).build())
                    .build(),
            )
            while (true) {
                val accepted = try {
                    withContext(Dispatchers.IO) { server.accept() }
                } catch (_: IOException) {
                    break
                }
                val streamId = UUID.randomUUID().toString()
                pendingAccepted[streamId] = PendingSocket(request.sessionId, accepted)
                val device = accepted.remoteDevice
                val mtu = accepted.maxReceivePacketSize.takeIf { it > 0 } ?: DEFAULT_L2CAP_MTU
                emit(
                    IncomingStream.newBuilder()
                        .setConnection(
                            IncomingConnection.newBuilder()
                                .setStreamId(streamId)
                                .setRemoteAddress(device.address.uppercase(Locale.US))
                                .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
                                .setMtu(mtu)
                                .build(),
                        )
                        .build(),
                )
            }
        } finally {
            listenerSet.remove(server)
            runCatching { server.close() }.onFailure {}
        }
    }

    fun acceptStream(requests: Flow<StreamChunk>): Flow<StreamChunk> = channelFlow {
        var sock: BluetoothSocket? = null
        var ownerSession: String? = null
        try {
            coroutineScope {
                var rxJob: Job? = null
                rxJob = launch {
                    try {
                        requests.collect { chunk ->
                            when (chunk.kindCase) {
                                StreamChunk.KindCase.ACCEPT -> {
                                    val hdr = chunk.accept
                                    val pending = pendingAccepted.remove(hdr.streamId)
                                        ?: throw StatusException(
                                            Status.NOT_FOUND.withDescription(
                                                "Unknown stream ${hdr.streamId}",
                                            ),
                                        )
                                    if (pending.sessionId != hdr.sessionId) {
                                        runCatching { pending.socket.close() }.onFailure {}
                                        throw StatusException(
                                            Status.PERMISSION_DENIED.withDescription(
                                                "Session mismatch",
                                            ),
                                        )
                                    }
                                    ownerSession = hdr.sessionId
                                    sock = pending.socket
                                    trackSocket(hdr.sessionId, pending.socket)
                                    send(buildReadyChunk(pending.socket, 0))
                                    launch(Dispatchers.IO) {
                                        try {
                                            pumpIncoming(pending.socket, this@channelFlow)
                                        } finally {
                                            rxJob?.cancel()
                                        }
                                    }
                                }

                                StreamChunk.KindCase.DATA -> {
                                    val active = sock
                                        ?: throw StatusException(
                                            Status.FAILED_PRECONDITION.withDescription(
                                                "Missing accept header",
                                            ),
                                        )
                                    val bytes = chunk.data.toByteArray()
                                    if (bytes.isNotEmpty()) {
                                        withContext(Dispatchers.IO) {
                                            active.outputStream.write(bytes)
                                            active.outputStream.flush()
                                        }
                                    }
                                }

                                else -> Unit
                            }
                        }
                    } finally {
                        runCatching { sock?.close() }.onFailure {}
                    }
                }
            }
        } finally {
            sock?.let { s ->
                ownerSession?.let { untrackSocket(it, s) }
                runCatching { s.close() }.onFailure {}
                Unit
            }
        }
    }

    fun releaseSession(sessionId: String) {
        activeListeners.remove(sessionId)?.forEach { runCatching { it.close() }.onFailure {} }
        activeSockets.remove(sessionId)?.forEach { runCatching { it.close() }.onFailure {} }
        val stale =
            pendingAccepted.entries.filter { it.value.sessionId == sessionId }.map { it.key }
        for (id in stale) {
            val pending = pendingAccepted.remove(id) ?: continue
            runCatching { pending.socket.close() }.onFailure {}
        }
    }

    fun close() {
        activeListeners.values.flatten().forEach { runCatching { it.close() }.onFailure {} }
        activeListeners.clear()
        activeSockets.values.flatten().forEach { runCatching { it.close() }.onFailure {} }
        activeSockets.clear()
        pendingAccepted.values.forEach { runCatching { it.socket.close() }.onFailure {} }
        pendingAccepted.clear()
    }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    private fun connectSocket(hdr: StreamOpenHeader): BluetoothSocket {
        requireConnectPermission()
        val adapter = requireAdapter()
        val device = adapter.getRemoteDevice(hdr.address.uppercase(Locale.US))
        val socket = when (hdr.transport) {
            StreamTransport.STREAM_TRANSPORT_L2CAP_LE -> {
                if (hdr.secure) {
                    device.createL2capChannel(hdr.psm)
                } else {
                    device.createInsecureL2capChannel(hdr.psm)
                }
            }

            StreamTransport.STREAM_TRANSPORT_RFCOMM,
            StreamTransport.UNRECOGNIZED,
            null,
            -> {
                val uuid = UUID.fromString(hdr.uuid.ifBlank { SPP_UUID })
                if (hdr.secure) {
                    device.createRfcommSocketToServiceRecord(uuid)
                } else {
                    device.createInsecureRfcommSocketToServiceRecord(uuid)
                }
            }
        }
        try {
            socket.connect()
        } catch (error: IOException) {
            runCatching { socket.close() }.onFailure {}
            throw StatusException(
                Status.UNAVAILABLE.withDescription("Bluetooth connect failed").withCause(error),
            )
        }
        return socket
    }

    private suspend fun pumpIncoming(socket: BluetoothSocket, out: ProducerScope<StreamChunk>) {
        val buf = ByteArray(IO_BUFFER_BYTES)
        val input = socket.inputStream
        try {
            while (true) {
                val read = input.read(buf)
                if (read <= 0) break
                out.send(
                    StreamChunk.newBuilder()
                        .setData(ByteString.copyFrom(buf, 0, read))
                        .build(),
                )
            }
        } catch (_: IOException) {
            // Peer closed or local cancellation closed socket.
        } finally {
            out.close()
        }
    }

    private fun buildReadyChunk(socket: BluetoothSocket, psm: Int): StreamChunk {
        val mtu = socket.maxReceivePacketSize.takeIf { it > 0 } ?: DEFAULT_L2CAP_MTU
        val device = socket.remoteDevice
        return StreamChunk.newBuilder()
            .setReady(
                StreamReady.newBuilder()
                    .setMtu(mtu)
                    .setRemoteAddress(device.address.uppercase(Locale.US))
                    .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
                    .setPsm(psm)
                    .build(),
            )
            .build()
    }

    private fun trackSocket(sessionId: String, socket: BluetoothSocket) {
        activeSockets.computeIfAbsent(sessionId) { ConcurrentHashMap.newKeySet() }.add(socket)
    }

    private fun untrackSocket(sessionId: String, socket: BluetoothSocket) {
        activeSockets[sessionId]?.remove(socket)
    }

    private fun requireConnectPermission() {
        if (!BluetoothPermissions.hasConnectPermission(context)) {
            throw StatusException(
                Status.PERMISSION_DENIED.withDescription("BLUETOOTH_CONNECT not granted"),
            )
        }
    }

    private fun requireAdapter(): BluetoothAdapter = adapterProvider()
        ?: throw StatusException(
            Status.UNAVAILABLE.withDescription("BluetoothAdapter unavailable"),
        )

    companion object {
        private const val SPP_UUID = "00001101-0000-1000-8000-00805f9b34fb"
        private const val DEFAULT_L2CAP_MTU = 672
        private const val IO_BUFFER_BYTES = 16 * 1024
    }
}
