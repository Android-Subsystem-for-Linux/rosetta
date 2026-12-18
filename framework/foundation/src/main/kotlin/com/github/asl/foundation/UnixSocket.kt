package com.github.asl.foundation

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.NativeUnixSocket
import com.github.asl.foundation.bindings.UnixSocketException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.SocketChannel
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Full-duplex `AF_UNIX` stream [Socket] backed by Rust (`libasl_foundation.so`).
 *
 * Supports native connect/read/write timeouts, `eventfd`-driven cancellation on [close],
 * `SO_LINGER`, `TIOCOUTQ`, `FIONREAD`, `SO_PEERCRED`, and `SCM_RIGHTS` FD passing.
 */
class UnixSocket private constructor(private val target: UnixAddress? = null) : Socket() {

    private val stateLock = Any()
    private val closed = AtomicBoolean(false)

    @Volatile
    private var native: NativeUnixSocket? = null

    @Volatile
    private var remote: UnixAddress? = null

    @Volatile
    private var localBound: UnixAddress? = null

    @Volatile
    private var connected = false

    @Volatile
    private var bound = false

    @Volatile
    private var inputShutdown = false

    @Volatile
    private var outputShutdown = false

    @Volatile
    private var soTimeout = 0

    @Volatile
    private var receiveBufferSize: Int? = null

    @Volatile
    private var sendBufferSize: Int? = null

    @Volatile
    private var soLinger = -1

    @Volatile
    private var keepAlive = false

    @Volatile
    private var reuseAddress = false

    @Volatile
    private var trafficClass = 0

    @Volatile
    private var inStream: InputStream? = null

    @Volatile
    private var outStream: OutputStream? = null

    override fun connect(endpoint: SocketAddress?) = connect(endpoint, 0)

    override fun connect(endpoint: SocketAddress?, timeout: Int) {
        if (endpoint == null) throw IllegalArgumentException("endpoint must not be null")
        val address = endpoint as? UnixAddress ?: target
            ?: throw IllegalArgumentException("Unsupported address type: $endpoint")
        if (timeout < 0) {
            throw IllegalArgumentException("connect timeout must not be negative: $timeout")
        }

        val handle = synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            if (connected) throw SocketException("Socket is already connected")
            ensureNativeLocked()
        }
        try {
            handle.connect(address.toNative(), timeout.toUInt())
        } catch (e: UnixSocketException) {
            discardIfUnbound(handle)
            throw translateUnixError(e)
        }
        synchronized(stateLock) {
            if (closed.get()) {
                throw SocketException("Socket is closed")
            }
            remote = address
            connected = true
            bound = true
        }
    }

    override fun bind(bindpoint: SocketAddress?) {
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            if (bound) throw SocketException("Socket is already bound")
            if (bindpoint == null) {
                bound = true
                return
            }
            if (bindpoint !is UnixAddress) {
                throw IllegalArgumentException("Unsupported address type: $bindpoint")
            }
            val handle = ensureNativeLocked()
            try {
                handle.bind(bindpoint.toNative())
            } catch (e: UnixSocketException) {
                discardNativeLocked(handle)
                throw translateUnixError(e)
            }
            localBound = bindpoint
            bound = true
        }
    }

    override fun getInputStream(): InputStream {
        val handle = requireConnected()
        return inStream ?: synchronized(stateLock) {
            inStream ?: UnixInputStream(handle).also { inStream = it }
        }
    }

    override fun getOutputStream(): OutputStream {
        val handle = requireConnected()
        return outStream ?: synchronized(stateLock) {
            outStream ?: UnixOutputStream(handle).also { outStream = it }
        }
    }

    override fun shutdownInput() {
        val handle = requireConnected()
        if (inputShutdown) return
        try {
            handle.shutdownInput()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
        inputShutdown = true
    }

    override fun shutdownOutput() {
        val handle = requireConnected()
        if (outputShutdown) return
        try {
            handle.shutdownOutput()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
        outputShutdown = true
    }

    override fun isConnected(): Boolean = connected

    override fun isBound(): Boolean = bound

    override fun isClosed(): Boolean = closed.get()

    override fun isInputShutdown(): Boolean = inputShutdown

    override fun isOutputShutdown(): Boolean = outputShutdown

    override fun getRemoteSocketAddress(): SocketAddress? = remote

    override fun getLocalSocketAddress(): SocketAddress? = localBound

    override fun getInetAddress(): InetAddress? = null

    override fun getLocalAddress(): InetAddress? = null

    override fun getPort(): Int = -1

    override fun getLocalPort(): Int = -1

    override fun getChannel(): SocketChannel? = null

    override fun setSoTimeout(timeout: Int) {
        if (timeout < 0) throw IllegalArgumentException("timeout must not be negative: $timeout")
        soTimeout = timeout
    }

    override fun getSoTimeout(): Int = soTimeout

    override fun setReceiveBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size must be positive: $size")
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            receiveBufferSize = size
            native?.let { handle ->
                try {
                    handle.setReceiveBufferSize(size.toUInt())
                } catch (e: UnixSocketException) {
                    throw translateUnixError(e)
                }
            }
        }
    }

    override fun getReceiveBufferSize(): Int = synchronized(stateLock) {
        receiveBufferSize ?: native?.let { handle ->
            try {
                handle.getReceiveBufferSize().toInt()
            } catch (e: UnixSocketException) {
                throw translateUnixError(e)
            }
        } ?: 0
    }

    override fun setSendBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size must be positive: $size")
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            sendBufferSize = size
            native?.let { handle ->
                try {
                    handle.setSendBufferSize(size.toUInt())
                } catch (e: UnixSocketException) {
                    throw translateUnixError(e)
                }
            }
        }
    }

    override fun getSendBufferSize(): Int = synchronized(stateLock) {
        sendBufferSize ?: native?.let { handle ->
            try {
                handle.getSendBufferSize().toInt()
            } catch (e: UnixSocketException) {
                throw translateUnixError(e)
            }
        } ?: 0
    }

    override fun setSoLinger(on: Boolean, linger: Int) {
        if (closed.get()) throw SocketException("Socket is closed")
        if (on && linger < 0) {
            throw IllegalArgumentException("invalid value for SO_LINGER: $linger")
        }
        val seconds = if (on) linger else 0
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            native?.let { handle ->
                try {
                    handle.setSoLinger(on, seconds.toUInt())
                } catch (e: UnixSocketException) {
                    throw translateUnixError(e)
                }
            }
            soLinger = if (on) linger else -1
        }
    }

    override fun getSoLinger(): Int = soLinger

    override fun setKeepAlive(on: Boolean) {
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            keepAlive = on
            native?.let { handle ->
                try {
                    handle.setKeepAlive(on)
                } catch (e: UnixSocketException) {
                    throw translateUnixError(e)
                }
            }
        }
    }

    override fun getKeepAlive(): Boolean = keepAlive

    override fun setReuseAddress(on: Boolean) {
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            reuseAddress = on
            native?.let { handle ->
                try {
                    handle.setReuseAddress(on)
                } catch (e: UnixSocketException) {
                    throw translateUnixError(e)
                }
            }
        }
    }

    override fun getReuseAddress(): Boolean = reuseAddress

    // AF_UNIX has no TCP_NODELAY; OkHttp invokes this unconditionally so treat as no-op.
    override fun setTcpNoDelay(on: Boolean) {}

    override fun getTcpNoDelay(): Boolean = false

    override fun setTrafficClass(tc: Int) {
        if (tc !in 0..MAX_TRAFFIC_CLASS) {
            throw IllegalArgumentException("trafficClass out of range: $tc")
        }
        trafficClass = tc
    }

    override fun getTrafficClass(): Int = trafficClass

    override fun setPerformancePreferences(connectionTime: Int, latency: Int, bandwidth: Int) {}

    override fun sendUrgentData(data: Int): Unit =
        throw SocketException("AF_UNIX does not support urgent data")

    override fun setOOBInline(on: Boolean) {
        if (on) throw SocketException("AF_UNIX does not support OOB data")
    }

    override fun getOOBInline(): Boolean = false

    /** Stages copies of [fds] for one-shot `SCM_RIGHTS` delivery on the next write. */
    @Throws(IOException::class)
    fun sendFileDescriptors(fds: List<ParcelFileDescriptor>) {
        val handle = requireConnected()
        try {
            handle.setSendFds(fds.map { it.fd })
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
    }

    /** Takes all file descriptors received via `SCM_RIGHTS` since the last call. */
    @Throws(IOException::class)
    fun takeReceivedFileDescriptors(): List<ParcelFileDescriptor> {
        val handle = requireConnected()
        return handle.takeReceivedFds().map { ParcelFileDescriptor.adoptFd(it) }
    }

    /** Returns peer process credentials (`SO_PEERCRED`). */
    @Throws(IOException::class)
    fun peerCredentials(): UnixPeerCredentials {
        val handle = requireConnected()
        val cred = try {
            handle.peerCredentials()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
        return UnixPeerCredentials(cred.pid, cred.uid.toInt(), cred.gid.toInt())
    }

    /** Returns queued outbound bytes in the kernel send buffer (`ioctl(TIOCOUTQ)`). */
    @Throws(IOException::class)
    fun pendingOutputBytes(): Int {
        val handle = requireConnected()
        return try {
            handle.pendingOutputBytes().toInt()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
    }

    /** Returns a duplicated [ParcelFileDescriptor] referencing this open socket. */
    @Throws(IOException::class)
    fun dupFileDescriptor(): ParcelFileDescriptor {
        val handle = requireConnected()
        val raw = try {
            handle.dupFd()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
        return ParcelFileDescriptor.adoptFd(raw)
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val handle = synchronized(stateLock) {
            native.also { native = null }
        } ?: return
        handle.closeSocket()
        handle.close()
    }

    override fun toString(): String =
        "UnixSocket[remote=$remote, local=$localBound, connected=$connected, closed=${closed.get()}]"

    private fun ensureNativeLocked(): NativeUnixSocket {
        native?.let { return it }
        val created = try {
            NativeUnixSocket()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
        try {
            applyStagedOptions(created)
        } catch (t: Throwable) {
            created.closeSocket()
            created.close()
            throw t
        }
        native = created
        return created
    }

    private fun applyStagedOptions(handle: NativeUnixSocket) {
        try {
            receiveBufferSize?.let { handle.setReceiveBufferSize(it.toUInt()) }
            sendBufferSize?.let { handle.setSendBufferSize(it.toUInt()) }
            if (soLinger >= 0) handle.setSoLinger(true, soLinger.toUInt())
            if (keepAlive) handle.setKeepAlive(true)
            if (reuseAddress) handle.setReuseAddress(true)
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
        }
    }

    private fun discardNativeLocked(handle: NativeUnixSocket) {
        if (native === handle) native = null
        handle.closeSocket()
        handle.close()
    }

    private fun discardIfUnbound(handle: NativeUnixSocket) {
        val discarded = synchronized(stateLock) {
            if (!bound && native === handle) {
                native = null
                true
            } else {
                false
            }
        }
        if (discarded) {
            handle.closeSocket()
            handle.close()
        }
    }

    private fun requireConnected(): NativeUnixSocket {
        if (closed.get()) throw SocketException("Socket is closed")
        if (!connected) throw SocketException("Socket is not connected")
        return native ?: throw SocketException("Socket is closed")
    }

    private inner class UnixInputStream(private val handle: NativeUnixSocket) : InputStream() {
        private val lock = Any()
        private var staging: ByteBuffer? = null
        private val singleByte = ByteArray(1)

        override fun read(): Int {
            val n = read(singleByte, 0, 1)
            return if (n < 0) -1 else singleByte[0].toInt() and BYTE_MASK
        }

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            if (off < 0 || len < 0 || len > b.size - off) throw IndexOutOfBoundsException()
            if (len == 0) return 0
            if (inputShutdown) return -1
            return synchronized(lock) {
                val buf = staging ?: ByteBuffer.allocateDirect(STAGING_BYTES).also { staging = it }
                val view: Buffer = buf
                view.clear()
                view.limit(minOf(len, buf.capacity()))
                val count = try {
                    handle.readInto(buf, soTimeout.toUInt())
                } catch (e: UnixSocketException) {
                    throw translateUnixError(e)
                }
                if (count > 0) {
                    view.position(0)
                    view.limit(count)
                    buf.get(b, off, count)
                }
                count
            }
        }

        override fun read(b: ByteArray): Int = read(b, 0, b.size)

        override fun available(): Int {
            if (inputShutdown) return 0
            return try {
                handle.available().toInt()
            } catch (e: UnixSocketException) {
                throw translateUnixError(e)
            }
        }

        override fun close() = this@UnixSocket.close()
    }

    private inner class UnixOutputStream(private val handle: NativeUnixSocket) : OutputStream() {
        private val lock = Any()
        private var staging: ByteBuffer? = null
        private val singleByte = ByteArray(1)

        override fun write(b: Int) {
            singleByte[0] = b.toByte()
            write(singleByte, 0, 1)
        }

        override fun write(b: ByteArray, off: Int, len: Int) {
            if (off < 0 || len < 0 || len > b.size - off) throw IndexOutOfBoundsException()
            if (closed.get()) throw SocketException("Socket is closed")
            if (outputShutdown) throw SocketException("Socket output is shutdown")
            if (len == 0) return
            synchronized(lock) {
                val buf = staging ?: ByteBuffer.allocateDirect(STAGING_BYTES).also { staging = it }
                val view: Buffer = buf
                var offset = off
                var remaining = len
                while (remaining > 0) {
                    val chunk = minOf(remaining, buf.capacity())
                    view.clear()
                    buf.put(b, offset, chunk)
                    view.flip()
                    try {
                        handle.writeFrom(buf, soTimeout.toUInt())
                    } catch (e: UnixSocketException) {
                        throw translateUnixError(e)
                    }
                    offset += chunk
                    remaining -= chunk
                }
            }
        }

        override fun write(b: ByteArray) = write(b, 0, b.size)

        override fun flush() {
            // Stream writes go directly to the kernel socket buffer.
        }

        override fun close() = this@UnixSocket.close()
    }

    companion object {
        private const val STAGING_BYTES = 16 * 1024
        private const val BYTE_MASK = 0xFF
        private const val MAX_TRAFFIC_CLASS = 255

        @JvmStatic
        fun newInstance(): UnixSocket = UnixSocket()

        /** Used by [UnixSocketFactory]: ignores non-UnixAddress endpoints passed by OkHttp. */
        internal fun forTarget(target: UnixAddress): UnixSocket = UnixSocket(target)

        @JvmStatic
        @JvmOverloads
        fun connectTo(address: UnixAddress, timeout: Int = 0): UnixSocket =
            newInstance().apply { connect(address, timeout) }

        internal fun accepted(handle: NativeUnixSocket, serverAddress: UnixAddress): UnixSocket =
            UnixSocket().apply {
                native = handle
                // OkHttp expects a non-null remote address even for anonymous AF_UNIX client peers.
                remote = serverAddress
                localBound = serverAddress
                connected = true
                bound = true
            }

        internal fun translateUnixError(error: UnixSocketException): IOException = when (error) {
            is UnixSocketException.Timeout ->
                SocketTimeoutException(error.detail).apply { initCause(error) }

            is UnixSocketException.Closed ->
                SocketException("Socket is closed").apply { initCause(error) }

            is UnixSocketException.OutputShutdown ->
                SocketException("Socket output is shutdown").apply { initCause(error) }

            is UnixSocketException.InvalidArgument ->
                SocketException(error.detail).apply { initCause(error) }

            is UnixSocketException.Os ->
                SocketException(error.detail).apply { initCause(error) }
        }
    }
}
