package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothServerSocket
import android.bluetooth.BluetoothSocket
import android.content.Context
import com.github.asl.sys.bluetooth.bindings.NativeStreamHandleInterface
import com.github.asl.sys.bluetooth.bindings.NativeStreamReady
import java.io.Closeable
import java.io.IOException
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

/**
 * Bridges Android [BluetoothSocket] / [BluetoothServerSocket] (Classic RFCOMM and BLE L2CAP CoC
 * on API 29+) directly to first-class UniFFI [NativeStreamHandleInterface] relays, keeping all
 * raw Unix FD ownership strictly inside Rust.
 */
internal class SocketStreamBridge(
    private val context: Context,
    private val adapterProvider: () -> BluetoothAdapter?,
) {
    private data class ListenerEntry(val sessionId: String, val server: BluetoothServerSocket)

    private data class PendingSocket(val sessionId: String, val socket: BluetoothSocket)

    private class ActiveSocket(val sessionId: String, val socket: BluetoothSocket)

    private val nextIncomingId = AtomicLong(1L)
    private val activeListeners = ConcurrentHashMap<ULong, ListenerEntry>()
    private val pendingAccepted = ConcurrentHashMap<ULong, PendingSocket>()
    private val activeSockets = ConcurrentHashMap.newKeySet<ActiveSocket>()

    suspend fun openStream(
        sessionId: String,
        transport: UByte,
        address: String,
        uuid: String,
        psm: UInt,
        secure: Boolean,
        stream: NativeStreamHandleInterface,
        scope: CoroutineScope,
    ): NativeStreamReady {
        val socket = withContext(Dispatchers.IO) {
            connectSocket(transport, address, uuid, psm, secure)
        }
        return startStreamPump(sessionId, socket, stream, scope)
    }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    suspend fun listenStream(
        sessionId: String,
        listenerId: ULong,
        transport: UByte,
        uuid: String,
        serviceName: String,
        secure: Boolean,
        scope: CoroutineScope,
        onIncoming: (
            listenerId: ULong,
            incomingId: ULong,
            peerAddress: String,
            peerAddrType: UByte,
            mtu: UInt,
        ) -> Unit,
    ): UInt {
        requireConnectPermission()
        val server = withContext(Dispatchers.IO) {
            openServerSocket(requireAdapter(), transport, uuid, serviceName, secure)
        }
        val entry = ListenerEntry(sessionId, server)
        activeListeners[listenerId] = entry
        val assignedPsm = if (transport == TRANSPORT_L2CAP_LE) server.psm.coerceAtLeast(0) else 0

        scope.launch(Dispatchers.IO) {
            try {
                while (true) {
                    val accepted = try {
                        server.accept()
                    } catch (_: IOException) {
                        break
                    }
                    val incomingId = nextIncomingId.getAndIncrement().toULong()
                    pendingAccepted[incomingId] = PendingSocket(sessionId, accepted)
                    val device = accepted.remoteDevice
                    val mtu = accepted.maxReceivePacketSize.takeIf { it > 0 } ?: DEFAULT_L2CAP_MTU
                    onIncoming(
                        listenerId,
                        incomingId,
                        device.address.uppercase(Locale.US),
                        AdapterMonitor.resolveAddressType(device),
                        mtu.toUInt(),
                    )
                }
            } finally {
                activeListeners.remove(listenerId, entry)
                closeQuietly(server)
            }
        }
        return assignedPsm.toUInt()
    }

    fun closeListener(listenerId: ULong) {
        activeListeners.remove(listenerId)?.let { closeQuietly(it.server) }
    }

    fun acceptStream(
        sessionId: String,
        incomingId: ULong,
        stream: NativeStreamHandleInterface,
        scope: CoroutineScope,
    ) {
        val pending = pendingAccepted.remove(incomingId)
            ?: error("Unknown pending incoming stream $incomingId")
        if (pending.sessionId != sessionId) {
            closeQuietly(pending.socket)
            error("Session mismatch on incoming stream $incomingId")
        }
        startStreamPump(sessionId, pending.socket, stream, scope)
    }

    fun releaseSession(sessionId: String) {
        activeListeners.entries.filter { it.value.sessionId == sessionId }.forEach { (id, entry) ->
            if (activeListeners.remove(id, entry)) closeQuietly(entry.server)
        }
        activeSockets.filter { it.sessionId == sessionId }.forEach { entry ->
            if (activeSockets.remove(entry)) closeQuietly(entry.socket)
        }
        pendingAccepted.entries.filter { it.value.sessionId == sessionId }.forEach { (id, entry) ->
            if (pendingAccepted.remove(id, entry)) closeQuietly(entry.socket)
        }
    }

    fun close() {
        activeListeners.values.forEach { closeQuietly(it.server) }
        activeListeners.clear()
        activeSockets.forEach { closeQuietly(it.socket) }
        activeSockets.clear()
        pendingAccepted.values.forEach { closeQuietly(it.socket) }
        pendingAccepted.clear()
    }

    private fun startStreamPump(
        sessionId: String,
        socket: BluetoothSocket,
        stream: NativeStreamHandleInterface,
        scope: CoroutineScope,
    ): NativeStreamReady {
        val entry = ActiveSocket(sessionId, socket)
        activeSockets.add(entry)
        val mtu = socket.maxReceivePacketSize.takeIf { it > 0 } ?: DEFAULT_L2CAP_MTU
        val device = socket.remoteDevice
        val ready = NativeStreamReady(
            mtu = mtu.toUInt(),
            peerAddress = device.address.uppercase(Locale.US),
            peerAddressType = AdapterMonitor.resolveAddressType(device),
        )

        val readerJob = scope.launch(Dispatchers.IO) {
            val buf = ByteArray(IO_BUFFER_BYTES)
            val input = socket.inputStream
            try {
                while (true) {
                    val read = input.read(buf)
                    if (read <= 0) break
                    if (!stream.send(buf.copyOf(read))) break
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: IOException) {
                // Remote peer or local close terminated the socket.
            } finally {
                activeSockets.remove(entry)
                closeQuietly(socket)
                stream.closeStream()
            }
        }

        scope.launch(Dispatchers.IO) {
            val output = socket.outputStream
            try {
                while (true) {
                    val chunk = stream.recv() ?: break
                    if (chunk.isNotEmpty()) output.write(chunk)
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: IOException) {
                // Remote peer or local close terminated the socket.
            } finally {
                closeQuietly(socket)
                readerJob.cancel()
            }
        }
        return ready
    }

    @SuppressLint("MissingPermission") // Caller verified BLUETOOTH_CONNECT.
    private fun openServerSocket(
        adapter: BluetoothAdapter,
        transport: UByte,
        uuid: String,
        serviceName: String,
        secure: Boolean,
    ): BluetoothServerSocket = if (transport == TRANSPORT_L2CAP_LE) {
        if (secure) {
            adapter.listenUsingL2capChannel()
        } else {
            adapter.listenUsingInsecureL2capChannel()
        }
    } else {
        val parsedUuid = UUID.fromString(uuid.ifBlank { SPP_UUID })
        val name = serviceName.ifBlank { "ASL Serial" }
        if (secure) {
            adapter.listenUsingRfcommWithServiceRecord(name, parsedUuid)
        } else {
            adapter.listenUsingInsecureRfcommWithServiceRecord(name, parsedUuid)
        }
    }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    private fun connectSocket(
        transport: UByte,
        address: String,
        uuid: String,
        psm: UInt,
        secure: Boolean,
    ): BluetoothSocket {
        requireConnectPermission()
        val device = requireAdapter().getRemoteDevice(address.uppercase(Locale.US))
        val socket = if (transport == TRANSPORT_L2CAP_LE) {
            if (secure) {
                device.createL2capChannel(psm.toInt())
            } else {
                device.createInsecureL2capChannel(psm.toInt())
            }
        } else {
            val parsedUuid = UUID.fromString(uuid.ifBlank { SPP_UUID })
            if (secure) {
                device.createRfcommSocketToServiceRecord(parsedUuid)
            } else {
                device.createInsecureRfcommSocketToServiceRecord(parsedUuid)
            }
        }
        try {
            socket.connect()
        } catch (error: IOException) {
            closeQuietly(socket)
            throw error
        }
        return socket
    }

    private fun requireConnectPermission() {
        check(BluetoothPermissions.hasConnectPermission(context)) {
            "BLUETOOTH_CONNECT not granted"
        }
    }

    private fun requireAdapter(): BluetoothAdapter =
        checkNotNull(adapterProvider()) { "BluetoothAdapter unavailable" }

    private fun closeQuietly(resource: Closeable?) {
        runCatching { resource?.close() }.onFailure {}
    }

    private companion object {
        const val TRANSPORT_L2CAP_LE: UByte = 1u
        const val SPP_UUID = "00001101-0000-1000-8000-00805f9b34fb"
        const val DEFAULT_L2CAP_MTU = 672
        const val IO_BUFFER_BYTES = 16 * 1024
    }
}
