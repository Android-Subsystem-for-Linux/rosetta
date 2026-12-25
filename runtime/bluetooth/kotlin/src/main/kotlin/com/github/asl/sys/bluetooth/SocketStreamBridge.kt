package com.github.asl.sys.bluetooth

import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothServerSocket
import android.bluetooth.BluetoothSocket
import android.content.Context
import android.util.Log
import com.github.asl.sys.bluetooth.bindings.NativeStreamHandleInterface
import com.github.asl.sys.bluetooth.bindings.NativeStreamReady
import java.io.Closeable
import java.io.IOException
import java.util.Locale
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.isActive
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
    private class InFlightOpen(val sessionId: String) {
        var cancelled: Boolean = false
    }

    private data class ListenerEntry(val sessionId: String, val server: BluetoothServerSocket)

    private data class PendingSocket(
        val sessionId: String,
        val socket: BluetoothSocket,
        val isLe: Boolean,
    )

    private class ActiveSocket(
        val sessionId: String,
        val socket: BluetoothSocket,
        val isLe: Boolean,
    )

    private val stateLock = Any()
    private var closed = false
    private val nextIncomingId = AtomicLong(1L)
    private val inFlightOpens = HashSet<InFlightOpen>()
    private val activeListeners = HashMap<ULong, ListenerEntry>()
    private val pendingAccepted = HashMap<ULong, PendingSocket>()
    private val activeSockets = HashSet<ActiveSocket>()

    @SuppressLint("MissingPermission") // Checked in createClientSocket.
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
        val token = beginInFlightOpen(sessionId)
        val isLe = transport == TRANSPORT_L2CAP_LE
        val socket = try {
            withContext(Dispatchers.IO) {
                createClientSocket(isLe, address, uuid, psm, secure)
            }
        } catch (error: Throwable) {
            finishInFlightOpen(token)
            stream.closeStream()
            throw error
        }

        // Register the unconnected socket under `stateLock` BEFORE blocking in `connect()` so
        // `releaseSession()` or `close()` immediately aborts `connect()` and never leaks it.
        val entry = ActiveSocket(sessionId, socket, isLe)
        val registered = synchronized(stateLock) {
            inFlightOpens.remove(token)
            if (closed || token.cancelled) {
                false
            } else {
                activeSockets.add(entry)
                true
            }
        }
        if (!registered) {
            closeQuietly(socket)
            stream.closeStream()
            throw IOException("Session $sessionId released before socket connect")
        }

        try {
            withContext(Dispatchers.IO) {
                socket.connect()
            }
        } catch (error: Throwable) {
            synchronized(stateLock) { activeSockets.remove(entry) }
            closeQuietly(socket)
            stream.closeStream()
            throw error
        }

        val stillOwned = synchronized(stateLock) { !closed && activeSockets.contains(entry) }
        if (!stillOwned) {
            closeQuietly(socket)
            stream.closeStream()
            throw IOException("Session $sessionId released during socket connect")
        }
        return startStreamPump(entry, stream, scope)
    }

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
        val token = beginInFlightOpen(sessionId)
        val isLe = transport == TRANSPORT_L2CAP_LE
        val server = try {
            withContext(Dispatchers.IO) {
                openServerSocket(isLe, uuid, serviceName, secure)
            }
        } catch (error: Throwable) {
            finishInFlightOpen(token)
            throw error
        }

        val entry = ListenerEntry(sessionId, server)
        val registered = synchronized(stateLock) {
            inFlightOpens.remove(token)
            if (closed || token.cancelled) {
                false
            } else {
                activeListeners[listenerId] = entry
                true
            }
        }
        if (!registered) {
            closeQuietly(server)
            throw IOException("Session $sessionId released before listener start")
        }

        val assignedPsm = if (isLe) server.psm.coerceAtLeast(0) else 0
        scope.launch(Dispatchers.IO) {
            try {
                while (true) {
                    val accepted = try {
                        server.accept()
                    } catch (_: IOException) {
                        break
                    }
                    val incomingId = nextIncomingId.getAndIncrement().toULong()
                    val acceptedAlive = synchronized(stateLock) {
                        if (closed || activeListeners[listenerId] !== entry) {
                            false
                        } else {
                            pendingAccepted[incomingId] = PendingSocket(sessionId, accepted, isLe)
                            true
                        }
                    }
                    if (!acceptedAlive) {
                        closeQuietly(accepted)
                        break
                    }
                    val mtu = accepted.maxReceivePacketSize.takeIf { it > 0 } ?: DEFAULT_L2CAP_MTU
                    try {
                        onIncoming(
                            listenerId,
                            incomingId,
                            accepted.remoteDevice.address.uppercase(Locale.US),
                            peerAddressType(accepted, isLe),
                            mtu.toUInt(),
                        )
                    } catch (error: Throwable) {
                        val dropped = synchronized(stateLock) {
                            pendingAccepted.remove(incomingId)
                        }
                        if (dropped != null) closeQuietly(dropped.socket)
                        if (error is CancellationException) throw error
                        Log.w(
                            BluetoothService.TAG,
                            "Failed to dispatch incoming stream $incomingId",
                            error,
                        )
                    }
                }
            } finally {
                synchronized(stateLock) {
                    if (activeListeners[listenerId] === entry) {
                        activeListeners.remove(listenerId)
                    }
                }
                closeQuietly(server)
            }
        }
        return assignedPsm.toUInt()
    }

    fun closeListener(sessionId: String, listenerId: ULong) {
        val removed = synchronized(stateLock) {
            val current = activeListeners[listenerId]
            if (current != null && current.sessionId == sessionId) {
                activeListeners.remove(listenerId)
            } else {
                null
            }
        }
        if (removed != null) closeQuietly(removed.server)
    }

    fun acceptStream(
        sessionId: String,
        incomingId: ULong,
        stream: NativeStreamHandleInterface,
        scope: CoroutineScope,
    ) {
        // Atomically transition `pendingAccepted` -> `activeSockets` under `stateLock` so a
        // concurrent `releaseSession()` cannot miss the socket in flight between the two maps.
        val entry = synchronized(stateLock) {
            val pending = pendingAccepted.remove(incomingId)
                ?: error("Unknown pending incoming stream $incomingId")
            if (closed || pending.sessionId != sessionId) {
                closeQuietly(pending.socket)
                stream.closeStream()
                error("Session mismatch or closed on incoming stream $incomingId")
            }
            ActiveSocket(sessionId, pending.socket, pending.isLe).also { activeSockets.add(it) }
        }
        startStreamPump(entry, stream, scope)
    }

    fun releaseSession(sessionId: String) {
        val toClose = ArrayList<Closeable>()
        synchronized(stateLock) {
            for (open in inFlightOpens) {
                if (open.sessionId == sessionId) open.cancelled = true
            }
            val listenerIt = activeListeners.entries.iterator()
            while (listenerIt.hasNext()) {
                val entry = listenerIt.next().value
                if (entry.sessionId == sessionId) {
                    toClose.add(entry.server)
                    listenerIt.remove()
                }
            }
            val socketIt = activeSockets.iterator()
            while (socketIt.hasNext()) {
                val entry = socketIt.next()
                if (entry.sessionId == sessionId) {
                    toClose.add(entry.socket)
                    socketIt.remove()
                }
            }
            val pendingIt = pendingAccepted.entries.iterator()
            while (pendingIt.hasNext()) {
                val entry = pendingIt.next().value
                if (entry.sessionId == sessionId) {
                    toClose.add(entry.socket)
                    pendingIt.remove()
                }
            }
        }
        toClose.forEach { closeQuietly(it) }
    }

    fun close() {
        val toClose = ArrayList<Closeable>()
        synchronized(stateLock) {
            closed = true
            for (open in inFlightOpens) {
                open.cancelled = true
            }
            activeListeners.values.forEach { toClose.add(it.server) }
            activeListeners.clear()
            activeSockets.forEach { toClose.add(it.socket) }
            activeSockets.clear()
            pendingAccepted.values.forEach { toClose.add(it.socket) }
            pendingAccepted.clear()
        }
        toClose.forEach { closeQuietly(it) }
    }

    private fun beginInFlightOpen(sessionId: String): InFlightOpen = synchronized(stateLock) {
        if (closed) throw IOException("SocketStreamBridge closed")
        InFlightOpen(sessionId).also { inFlightOpens.add(it) }
    }

    private fun finishInFlightOpen(token: InFlightOpen) {
        synchronized(stateLock) { inFlightOpens.remove(token) }
    }

    private fun startStreamPump(
        entry: ActiveSocket,
        stream: NativeStreamHandleInterface,
        scope: CoroutineScope,
    ): NativeStreamReady {
        val socket = entry.socket
        if (!scope.isActive) {
            synchronized(stateLock) { activeSockets.remove(entry) }
            closeQuietly(socket)
            stream.closeStream()
            throw CancellationException("Stream bridge scope cancelled")
        }
        val mtu = socket.maxReceivePacketSize.takeIf { it > 0 } ?: DEFAULT_L2CAP_MTU
        val ready = NativeStreamReady(
            mtu = mtu.toUInt(),
            peerAddress = socket.remoteDevice.address.uppercase(Locale.US),
            peerAddressType = peerAddressType(socket, entry.isLe),
        )

        val readerJob = scope.launch(Dispatchers.IO) {
            val buf = ByteArray(IO_BUFFER_BYTES)
            try {
                val input = socket.inputStream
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
                synchronized(stateLock) { activeSockets.remove(entry) }
                closeQuietly(socket)
                stream.closeStream()
            }
        }

        scope.launch(Dispatchers.IO) {
            try {
                val output = socket.outputStream
                while (true) {
                    val chunk = stream.recv() ?: break
                    if (chunk.isNotEmpty()) output.write(chunk)
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: IOException) {
                // Remote peer or local close terminated the socket.
            } finally {
                synchronized(stateLock) { activeSockets.remove(entry) }
                closeQuietly(socket)
                readerJob.cancel()
            }
        }
        return ready
    }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    private fun createClientSocket(
        isLe: Boolean,
        address: String,
        uuid: String,
        psm: UInt,
        secure: Boolean,
    ): BluetoothSocket {
        requireConnectPermission()
        val device = requireAdapter().getRemoteDevice(address.uppercase(Locale.US))
        return if (isLe) {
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
    }

    @SuppressLint("MissingPermission") // Checked via requireConnectPermission.
    private fun openServerSocket(
        isLe: Boolean,
        uuid: String,
        serviceName: String,
        secure: Boolean,
    ): BluetoothServerSocket {
        requireConnectPermission()
        val adapter = requireAdapter()
        return if (isLe) {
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
    }

    private fun peerAddressType(socket: BluetoothSocket, isLe: Boolean): UByte = if (isLe) {
        AdapterMonitor.resolveAddressType(socket.remoteDevice)
    } else {
        AdapterMonitor.ADDR_TYPE_BREDR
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
