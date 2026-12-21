package com.github.asl.foundation.uds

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
 * Full-duplex `AF_UNIX` stream [Socket] backed by Rust (`libasl.foundation.jvm.so`).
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
        } catch (e: IllegalStateException) {
            if (closed.get()) throw SocketException("Socket is closed").apply { initCause(e) }
            throw e
        }
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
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
                if (native === handle) native = null
                handle.closeSocket()
                handle.close()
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
        callNative { handle.shutdownInput() }
        inputShutdown = true
    }

    override fun shutdownOutput() {
        val handle = requireConnected()
        if (outputShutdown) return
        callNative { handle.shutdownOutput() }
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
        updateOption({ it.setReceiveBufferSize(size.toUInt()) }) { receiveBufferSize = size }
    }

    override fun getReceiveBufferSize(): Int = synchronized(stateLock) {
        receiveBufferSize ?: native?.let { callNative { it.getReceiveBufferSize().toInt() } } ?: 0
    }

    override fun setSendBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size must be positive: $size")
        updateOption({ it.setSendBufferSize(size.toUInt()) }) { sendBufferSize = size }
    }

    override fun getSendBufferSize(): Int = synchronized(stateLock) {
        sendBufferSize ?: native?.let { callNative { it.getSendBufferSize().toInt() } } ?: 0
    }

    override fun setSoLinger(on: Boolean, linger: Int) {
        if (on && linger < 0) {
            throw IllegalArgumentException("invalid value for SO_LINGER: $linger")
        }
        val seconds = if (on) linger else 0
        updateOption({ it.setSoLinger(on, seconds.toUInt()) }) { soLinger = if (on) linger else -1 }
    }

    override fun getSoLinger(): Int = soLinger

    override fun setKeepAlive(on: Boolean) =
        updateOption({ it.setKeepAlive(on) }) { keepAlive = on }

    override fun getKeepAlive(): Boolean = keepAlive

    override fun setReuseAddress(on: Boolean) =
        updateOption({ it.setReuseAddress(on) }) { reuseAddress = on }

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
        callNative { handle.setSendFds(fds.map { it.fd }) }
    }

    /** Takes all file descriptors received via `SCM_RIGHTS` since the last call. */
    @Throws(IOException::class)
    fun takeReceivedFileDescriptors(): List<ParcelFileDescriptor> =
        callNative { requireConnected().takeReceivedFds() }.map { ParcelFileDescriptor.adoptFd(it) }

    /** Returns peer process credentials (`SO_PEERCRED`). */
    @Throws(IOException::class)
    fun peerCredentials(): UnixPeerCredentials {
        val cred = callNative { requireConnected().peerCredentials() }
        return UnixPeerCredentials(cred.pid, cred.uid.toInt(), cred.gid.toInt())
    }

    /** Returns queued outbound bytes in the kernel send buffer (`ioctl(TIOCOUTQ)`). */
    @Throws(IOException::class)
    fun pendingOutputBytes(): Int = callNative { requireConnected().pendingOutputBytes().toInt() }

    /** Returns a duplicated [ParcelFileDescriptor] referencing this open socket. */
    @Throws(IOException::class)
    fun dupFileDescriptor(): ParcelFileDescriptor =
        ParcelFileDescriptor.adoptFd(callNative { requireConnected().dupFd() })

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val handle = synchronized(stateLock) {
            native.also { native = null }
        } ?: return
        try {
            handle.closeSocket()
        } catch (_: IllegalStateException) {
            // Concurrent teardown already destroyed the UniFFI handle.
        } finally {
            handle.close()
        }
    }

    override fun toString(): String =
        "UnixSocket[remote=$remote, local=$localBound, connected=$connected, closed=${closed.get()}]"

    private inline fun <T> callNative(block: () -> T): T = try {
        block()
    } catch (e: UnixSocketException) {
        throw translateUnixError(e)
    } catch (e: IllegalStateException) {
        if (closed.get()) throw SocketException("Socket is closed").apply { initCause(e) }
        throw e
    }

    private inline fun updateOption(
        applyNative: (NativeUnixSocket) -> Unit,
        updateCached: () -> Unit,
    ) {
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            native?.let { handle -> callNative { applyNative(handle) } }
            updateCached()
        }
    }

    private fun ensureNativeLocked(): NativeUnixSocket {
        native?.let { return it }
        val created = mapUnixError { NativeUnixSocket() }
        try {
            mapUnixError {
                receiveBufferSize?.let { created.setReceiveBufferSize(it.toUInt()) }
                sendBufferSize?.let { created.setSendBufferSize(it.toUInt()) }
                if (soLinger >= 0) created.setSoLinger(true, soLinger.toUInt())
                if (keepAlive) created.setKeepAlive(true)
                if (reuseAddress) created.setReuseAddress(true)
            }
        } catch (t: Throwable) {
            created.closeSocket()
            created.close()
            throw t
        }
        native = created
        return created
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
                val count = callNative { handle.readInto(buf, soTimeout.toUInt()) }
                if (count > 0) {
                    view.position(0)
                    view.limit(count)
                    buf.get(b, off, count)
                }
                count
            }
        }

        override fun read(b: ByteArray): Int = read(b, 0, b.size)

        override fun available(): Int =
            if (inputShutdown) 0 else callNative { handle.available().toInt() }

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
                    callNative { handle.writeFrom(buf, soTimeout.toUInt()) }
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

        internal inline fun <T> mapUnixError(block: () -> T): T = try {
            block()
        } catch (e: UnixSocketException) {
            throw translateUnixError(e)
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

        internal fun unsupported(): Nothing = throw IOException("AF_UNIX 无 host:port 语义")
    }
}
