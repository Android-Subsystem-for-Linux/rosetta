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
import java.io.Closeable
import java.io.IOException
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.channels.ProducerScope
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.channelFlow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.job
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

    private data class OpenedStream(
        val sessionId: String,
        val socket: BluetoothSocket,
        val psm: Int,
    )

    private val pendingAccepted = ConcurrentHashMap<String, PendingSocket>()
    private val activeListeners = ConcurrentHashMap<String, MutableSet<BluetoothServerSocket>>()
    private val activeSockets = ConcurrentHashMap<String, MutableSet<BluetoothSocket>>()

    fun openStream(requests: Flow<StreamChunk>): Flow<StreamChunk> =
        bridgeStream(requests, StreamChunk.KindCase.OPEN, "open") { chunk ->
            val hdr = chunk.open
            OpenedStream(hdr.sessionId, withContext(Dispatchers.IO) { connectSocket(hdr) }, hdr.psm)
        }

    fun acceptStream(requests: Flow<StreamChunk>): Flow<StreamChunk> =
        bridgeStream(requests, StreamChunk.KindCase.ACCEPT, "accept") { chunk ->
            val hdr = chunk.accept
            val pending = pendingAccepted.remove(hdr.streamId)
                ?: throw statusError(Status.NOT_FOUND, "Unknown stream ${hdr.streamId}")
            if (pending.sessionId != hdr.sessionId) {
                closeQuietly(pending.socket)
                throw statusError(Status.PERMISSION_DENIED, "Session mismatch")
            }
            OpenedStream(hdr.sessionId, pending.socket, 0)
        }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    fun listenStream(request: ListenRequest): Flow<IncomingStream> = flow {
        requireConnectPermission()
        val server = withContext(Dispatchers.IO) { openServerSocket(requireAdapter(), request) }
        val listeners = activeListeners.computeIfAbsent(request.sessionId) {
            ConcurrentHashMap.newKeySet()
        }
        listeners.add(server)
        try {
            val psm = if (request.transport == StreamTransport.STREAM_TRANSPORT_L2CAP_LE) {
                server.psm
            } else {
                0
            }
            emit(
                IncomingStream.newBuilder()
                    .setReady(ListenerReady.newBuilder().setPsm(psm))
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
                val conn = IncomingConnection.newBuilder()
                    .setStreamId(streamId)
                    .setRemoteAddress(device.address.uppercase(Locale.US))
                    .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
                    .setMtu(mtu)
                emit(IncomingStream.newBuilder().setConnection(conn).build())
            }
        } finally {
            listeners.remove(server)
            closeQuietly(server)
        }
    }

    fun releaseSession(sessionId: String) {
        activeListeners.remove(sessionId)?.forEach(::closeQuietly)
        activeSockets.remove(sessionId)?.forEach(::closeQuietly)
        val stale =
            pendingAccepted.entries.filter { it.value.sessionId == sessionId }.map { it.key }
        stale.forEach { id -> closeQuietly(pendingAccepted.remove(id)?.socket) }
    }

    fun close() {
        activeListeners.values.flatten().forEach(::closeQuietly)
        activeListeners.clear()
        activeSockets.values.flatten().forEach(::closeQuietly)
        activeSockets.clear()
        pendingAccepted.values.forEach { closeQuietly(it.socket) }
        pendingAccepted.clear()
    }

    private fun bridgeStream(
        requests: Flow<StreamChunk>,
        headerKind: StreamChunk.KindCase,
        headerName: String,
        resolveHeader: suspend (StreamChunk) -> OpenedStream,
    ): Flow<StreamChunk> = channelFlow {
        var opened: OpenedStream? = null
        try {
            coroutineScope {
                launch {
                    val readerJob = coroutineContext.job
                    try {
                        requests.collect { chunk ->
                            when (chunk.kindCase) {
                                headerKind -> {
                                    if (opened != null) {
                                        throw statusError(
                                            Status.INVALID_ARGUMENT,
                                            "Duplicate $headerName header",
                                        )
                                    }
                                    val stream = resolveHeader(chunk)
                                    opened = stream
                                    activeSockets
                                        .computeIfAbsent(stream.sessionId) {
                                            ConcurrentHashMap.newKeySet()
                                        }
                                        .add(stream.socket)
                                    send(buildReadyChunk(stream.socket, stream.psm))
                                    launch(Dispatchers.IO) {
                                        try {
                                            pumpIncoming(stream.socket, this@channelFlow)
                                        } finally {
                                            readerJob.cancel()
                                        }
                                    }
                                }

                                StreamChunk.KindCase.DATA -> {
                                    val active = opened?.socket ?: throw statusError(
                                        Status.FAILED_PRECONDITION,
                                        "Missing $headerName header",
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
                        closeQuietly(opened?.socket)
                    }
                }
            }
        } finally {
            opened?.let { stream ->
                activeSockets[stream.sessionId]?.remove(stream.socket)
                closeQuietly(stream.socket)
            }
        }
    }

    @SuppressLint("MissingPermission") // Caller verified BLUETOOTH_CONNECT.
    private fun openServerSocket(
        adapter: BluetoothAdapter,
        request: ListenRequest,
    ): BluetoothServerSocket = if (request.transport == StreamTransport.STREAM_TRANSPORT_L2CAP_LE) {
        if (request.secure) {
            adapter.listenUsingL2capChannel()
        } else {
            adapter.listenUsingInsecureL2capChannel()
        }
    } else {
        val uuid = UUID.fromString(request.uuid.ifBlank { SPP_UUID })
        val name = request.serviceName.ifBlank { "ASL Serial" }
        if (request.secure) {
            adapter.listenUsingRfcommWithServiceRecord(name, uuid)
        } else {
            adapter.listenUsingInsecureRfcommWithServiceRecord(name, uuid)
        }
    }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    private fun connectSocket(hdr: StreamOpenHeader): BluetoothSocket {
        requireConnectPermission()
        val device = requireAdapter().getRemoteDevice(hdr.address.uppercase(Locale.US))
        val socket = if (hdr.transport == StreamTransport.STREAM_TRANSPORT_L2CAP_LE) {
            if (hdr.secure) {
                device.createL2capChannel(hdr.psm)
            } else {
                device.createInsecureL2capChannel(hdr.psm)
            }
        } else {
            val uuid = UUID.fromString(hdr.uuid.ifBlank { SPP_UUID })
            if (hdr.secure) {
                device.createRfcommSocketToServiceRecord(uuid)
            } else {
                device.createInsecureRfcommSocketToServiceRecord(uuid)
            }
        }
        try {
            socket.connect()
        } catch (error: IOException) {
            closeQuietly(socket)
            throw statusError(Status.UNAVAILABLE, "Bluetooth connect failed", error)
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
                val chunk = StreamChunk.newBuilder()
                    .setData(ByteString.copyFrom(buf, 0, read))
                    .build()
                out.send(chunk)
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
        val ready = StreamReady.newBuilder()
            .setMtu(mtu)
            .setRemoteAddress(device.address.uppercase(Locale.US))
            .setRemoteAddressType(AdapterMonitor.resolveAddressType(device))
            .setPsm(psm)
        return StreamChunk.newBuilder().setReady(ready).build()
    }

    private fun requireConnectPermission() {
        if (!BluetoothPermissions.hasConnectPermission(context)) {
            throw statusError(Status.PERMISSION_DENIED, "BLUETOOTH_CONNECT not granted")
        }
    }

    private fun requireAdapter(): BluetoothAdapter =
        adapterProvider() ?: throw statusError(Status.UNAVAILABLE, "BluetoothAdapter unavailable")

    private fun statusError(
        status: Status,
        description: String,
        cause: Throwable? = null,
    ): StatusException = StatusException(
        status.withDescription(description).let { if (cause != null) it.withCause(cause) else it },
    )

    private fun closeQuietly(resource: Closeable?) {
        runCatching { resource?.close() }.onFailure {}
    }

    companion object {
        private const val SPP_UUID = "00001101-0000-1000-8000-00805f9b34fb"
        private const val DEFAULT_L2CAP_MTU = 672
        private const val IO_BUFFER_BYTES = 16 * 1024
    }
}
