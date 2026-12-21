package com.github.asl.foundation.uds

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.NativeUnixServerSocket
import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketException
import java.nio.channels.ServerSocketChannel
import java.util.concurrent.atomic.AtomicBoolean

/**
 * `AF_UNIX` listening [ServerSocket] backed by Rust (`libasl.foundation.jvm.so`).
 *
 * Supports explicit listen backlog, accept timeout, `eventfd` wakeup on [close], and same-UID
 * `SO_PEERCRED` peer filtering.
 */
class UnixServerSocket private constructor() : ServerSocket() {

    private val stateLock = Any()
    private val closed = AtomicBoolean(false)

    @Volatile
    private var native: NativeUnixServerSocket? = null

    @Volatile
    private var local: UnixAddress? = null

    @Volatile
    private var bound = false

    @Volatile
    private var soTimeout = 0

    @Volatile
    private var receiveBufferSize: Int? = null

    @Volatile
    private var reuseAddress = false

    override fun bind(endpoint: SocketAddress?) = bind(endpoint, DEFAULT_BACKLOG)

    override fun bind(endpoint: SocketAddress?, backlog: Int) {
        if (endpoint == null) {
            throw SocketException("AF_UNIX requires an explicit endpoint address")
        }
        if (endpoint !is UnixAddress) {
            throw IllegalArgumentException("Unsupported address type: $endpoint")
        }
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            if (bound) throw SocketException("Socket is already bound")
            native = UnixSocket.mapUnixError {
                NativeUnixServerSocket.bindAndListen(
                    address = endpoint.toNative(),
                    backlog = backlog,
                    receiveBufferSize = receiveBufferSize?.toUInt(),
                    reuseAddress = reuseAddress,
                )
            }
            local = endpoint
            bound = true
        }
    }

    override fun accept(): Socket {
        if (!bound) throw SocketException("Socket is not bound")
        if (closed.get()) throw SocketException("Socket is closed")
        val handle = native ?: throw SocketException("Socket is closed")
        val serverAddress = local ?: throw SocketException("Socket is not bound")
        val peer = callNative {
            handle.accept(
                timeoutMs = soTimeout.toUInt(),
                requireSameUid = true,
                receiveBufferSize = receiveBufferSize?.toUInt(),
            )
        }
        return UnixSocket.accepted(peer, serverAddress)
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val handle = synchronized(stateLock) {
            native.also { native = null }
        } ?: return
        try {
            handle.shutdown()
        } catch (_: IllegalStateException) {
            // Concurrent teardown already destroyed the UniFFI handle.
        } finally {
            handle.close()
        }
    }

    override fun isClosed(): Boolean = closed.get()

    override fun isBound(): Boolean = bound

    override fun getLocalSocketAddress(): SocketAddress? = local

    override fun getInetAddress(): InetAddress? = null

    override fun getLocalPort(): Int = -1

    override fun getChannel(): ServerSocketChannel? = null

    override fun setSoTimeout(timeout: Int) {
        if (timeout < 0) throw SocketException("timeout must not be negative: $timeout")
        soTimeout = timeout
    }

    override fun getSoTimeout(): Int = soTimeout

    override fun setReceiveBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size must be positive: $size")
        synchronized(stateLock) {
            if (!closed.get()) {
                native?.let { handle ->
                    UnixSocket.mapUnixError { handle.setReceiveBufferSize(size.toUInt()) }
                }
            }
            receiveBufferSize = size
        }
    }

    override fun getReceiveBufferSize(): Int = receiveBufferSize ?: synchronized(stateLock) {
        if (closed.get()) {
            0
        } else {
            native?.let { UnixSocket.mapUnixError { it.getReceiveBufferSize().toInt() } } ?: 0
        }
    }

    override fun setReuseAddress(on: Boolean) {
        synchronized(stateLock) {
            if (!closed.get()) {
                native?.let { handle -> UnixSocket.mapUnixError { handle.setReuseAddress(on) } }
            }
            reuseAddress = on
        }
    }

    override fun getReuseAddress(): Boolean = reuseAddress

    override fun setPerformancePreferences(connectionTime: Int, latency: Int, bandwidth: Int) {}

    /** Returns a duplicated [ParcelFileDescriptor] referencing this listening socket. */
    @Throws(IOException::class)
    fun dupFileDescriptor(): ParcelFileDescriptor {
        if (closed.get()) throw SocketException("Socket is closed")
        val handle = native ?: throw SocketException("Socket is not bound")
        return ParcelFileDescriptor.adoptFd(callNative { handle.dupFd() })
    }

    override fun toString(): String = "UnixServerSocket[addr=$local, closed=${closed.get()}]"

    private inline fun <T> callNative(block: () -> T): T = try {
        UnixSocket.mapUnixError(block)
    } catch (e: IllegalStateException) {
        if (closed.get()) throw SocketException("Socket is closed").apply { initCause(e) }
        throw e
    }

    companion object {
        private const val DEFAULT_BACKLOG = 50

        @JvmStatic
        fun newInstance(): UnixServerSocket = UnixServerSocket()
    }
}
