/*
 * UnixSocket.kt —— AF_UNIX 流 socket(对标 java.net.Socket;自研 junixsocket 替代)。
 *
 * 实现边界(逐条核对过 AOSP 源码 core/java/android/net/ 与
 * core/jni/android_net_LocalSocketImpl.cpp,main 与 oreo-mr1 一致):
 *
 * 未实现(直接 throw UnsupportedOperationException)→ 自实现:
 *  - LocalSocket.connect(addr, timeout):由 Dispatchers.IO 承载阻塞
 *    connect，超时后关闭 socket。
 *  - LocalSocket.getRemoteSocketAddress()/isClosed()/isInputShutdown()/
 *    isOutputShutdown():状态全部自维护。
 *
 * 真实存在、经 LocalSocket 公开:connect/bind/close、shutdownInput/Output
 * (Os.shutdown SHUT_RD/SHUT_WR)、SO_TIMEOUT/SO_RCVBUF/SO_SNDBUF、
 * setFileDescriptorsForSend/getAncillaryFileDescriptors/getPeerCredentials。
 *
 * 真实存在但 LocalSocket 未公开 → 经 android.system.Os 直达 fd:
 * SO_KEEPALIVE、SO_REUSEADDR。
 *
 * 经 framework/compat/jna 的 LibC(经公开 ParcelFileDescriptor.dup 取原生 fd,
 * 零 @hide 反射)直达 libc:SO_LINGER(setsockopt)与待发字节查询
 * pendingOutputBytes(ioctl TIOCOUTQ)。
 *
 * 语义差异(包装层修正):
 *  - SO_TIMEOUT 实为 SO_RCVTIMEO + SO_SNDTIMEO(读/写都生效);fd 是阻塞
 *    式的,超时表现为 EAGAIN("Try again")→ 翻译为 SocketTimeoutException。
 *  - JNI 已把 read EOF 的 0 正确映射为 -1(socket_read/socket_readba)。
 *  - 出站 fd 数组【发送后不会自动清除】(JNI 每次写都读取该字段),
 *    若只发一次,写完需自行 setFileDescriptorsForSend(null)。
 */
package com.github.asl.foundation

import android.net.Credentials
import android.net.LocalSocket
import android.system.OsConstants
import com.github.asl.compat.jna.LibC
import java.io.FileDescriptor
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.InetAddress
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.channels.SocketChannel
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import kotlinx.coroutines.DelicateCoroutinesApi
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.GlobalScope
import kotlinx.coroutines.launch

class UnixSocket private constructor(
    /** 工厂指定的固定目标:transport 传入的非 UnixAddress 端点一律改连这里。 */
    private val target: UnixAddress? = null,
) : Socket() {

    companion object {

        @JvmStatic
        fun newInstance(): UnixSocket = UnixSocket()

        /** 供 [UnixSocketFactory]:connect 忽略 transport 给的 InetSocketAddress。 */
        internal fun forTarget(target: UnixAddress): UnixSocket = UnixSocket(target)

        /** 创建并连接(timeout=0 表示无限等待)。 */
        @JvmStatic
        @JvmOverloads
        fun connectTo(address: UnixAddress, timeout: Int = 0): UnixSocket =
            newInstance().apply { connect(address, timeout) }

        /** 服务端 accept 产物(包内)。 */
        internal fun accepted(conn: LocalSocket, serverAddress: UnixAddress): UnixSocket =
            UnixSocket().apply {
                this.conn = conn
                // AF_UNIX 无从获知对端名(通常匿名):谎报为服务端地址
                // (OkHttp transport 需要非 null)。
                this.remote = serverAddress
                this.localBound = serverAddress
                this.connected = true
                this.bound = true
            }
    }

    @Volatile
    private var conn: LocalSocket? = null

    /** 对端地址(connect 目标 / accept 时谎报的服务端地址)。 */
    @Volatile
    private var remote: UnixAddress? = null

    /** 本地绑定地址(bind 显式指定 / accept 时即服务端地址)。 */
    @Volatile
    private var localBound: UnixAddress? = null

    private val closed = AtomicBoolean(false)

    // 状态面:close 后保持(java.net.Socket 语义:close 不清除连接/绑定状态)
    @Volatile
    private var connected = false

    @Volatile
    private var bound = false

    @Volatile
    private var inputShutdown = false

    @Volatile
    private var outputShutdown = false

    // ── 选项面(未建 fd 前暂存,connect/bind 时生效;建 fd 后立即下发) ──

    @Volatile
    private var soTimeout = 0

    @Volatile
    private var receiveBufferSize: Int? = null

    @Volatile
    private var sendBufferSize: Int? = null

    /** -1 = 关闭(默认);>= 0 = 开启的 linger 秒数。 */
    @Volatile
    private var soLinger = -1

    @Volatile
    private var keepAlive = false

    @Volatile
    private var reuseAddress = false

    /** AF_UNIX 无 IP ToS,仅存储(取值校验同 java.net.Socket)。 */
    @Volatile
    private var trafficClass = 0

    @Volatile
    private var inStream: InputStream? = null

    @Volatile
    private var outStream: OutputStream? = null

    // ── 连接面 ──

    override fun connect(endpoint: SocketAddress?) = connect(endpoint, 0)

    @OptIn(DelicateCoroutinesApi::class)
    override fun connect(endpoint: SocketAddress?, timeout: Int) {
        if (endpoint == null) throw IllegalArgumentException("endpoint 为 null")
        val address = endpoint as? UnixAddress ?: target
            ?: throw IllegalArgumentException("Unsupported address type: $endpoint")
        if (timeout < 0) throw IllegalArgumentException("connect timeout 不得为负: $timeout")
        synchronized(this) {
            if (closed.get()) throw SocketException("Socket is closed")
            if (connected) throw SocketException("Socket is already connected")
            val c = conn ?: LocalSocket().also { conn = it }
            if (closed.get()) {
                discardConn(c)
                throw SocketException("Socket is closed")
            }
            if (timeout > 0) {
                // 边界:LocalSocket.connect(addr, timeout) 未实现(直接 throw)。
                // IO 调度器执行阻塞 connect；到期关闭 socket。
                val failure = AtomicReference<IOException>()
                val done = CountDownLatch(1)
                GlobalScope.launch(Dispatchers.IO) {
                    try {
                        c.connect(address.address)
                    } catch (e: IOException) {
                        failure.set(e)
                    } finally {
                        done.countDown()
                    }
                }
                val finished = try {
                    done.await(timeout.toLong(), TimeUnit.MILLISECONDS)
                } catch (e: InterruptedException) {
                    Thread.currentThread().interrupt()
                    discardConn(c)
                    throw SocketException("Connect interrupted").also { it.initCause(e) }
                }
                if (!finished) {
                    discardConn(c)
                    throw SocketTimeoutException("Connect timed out after ${timeout}ms")
                }
                if (closed.get()) {
                    discardConn(c)
                    throw SocketException("Socket is closed")
                }
                failure.get()?.let {
                    discardConn(c)
                    throw it
                }
            } else {
                try {
                    c.connect(address.address)
                } catch (t: Throwable) {
                    discardConn(c)
                    throw t
                }
                if (closed.get()) {
                    discardConn(c)
                    throw SocketException("Socket is closed")
                }
            }
            remote = address
            connected = true
            bound = true
            applyOptions(c)
        }
    }

    /** 客户端本地绑定(AF_UNIX 同样支持先 bind 命名本地端,再 connect)。 */
    override fun bind(bindpoint: SocketAddress?) {
        synchronized(this) {
            if (closed.get()) throw SocketException("Socket is closed")
            if (bound) throw SocketException("Socket is already bound")
            if (bindpoint == null) {
                // 匿名绑定:connect 时由内核自动处理,仅记状态。
                bound = true
                return
            }
            if (bindpoint !is UnixAddress) {
                throw IllegalArgumentException("Unsupported address type: $bindpoint")
            }
            val c = conn ?: LocalSocket().also { conn = it }
            if (closed.get()) {
                discardConn(c)
                throw SocketException("Socket is closed")
            }
            try {
                c.bind(bindpoint.address)
            } catch (t: Throwable) {
                discardConn(c)
                throw t
            }
            localBound = bindpoint
            bound = true
            applyOptions(c)
        }
    }

    /** 暂存选项在 fd 就绪(connect/bind)后统一下发。 */
    private fun applyOptions(c: LocalSocket) {
        receiveBufferSize?.let { c.receiveBufferSize = it }
        sendBufferSize?.let { c.sendBufferSize = it }
        if (soTimeout > 0) c.soTimeout = soTimeout
        val fd = c.fileDescriptor ?: return
        if (reuseAddress) fd.setSockOpt(OsConstants.SO_REUSEADDR, 1)
        if (keepAlive) fd.setSockOpt(OsConstants.SO_KEEPALIVE, 1)
        if (soLinger >= 0) fd.setSoLinger(true, soLinger)
    }

    private fun requireConnected(): LocalSocket {
        if (closed.get()) throw SocketException("Socket is closed")
        if (!connected) throw SocketException("Socket is not connected")
        return conn ?: throw SocketException("Socket is not connected")
    }

    private fun discardConn(c: LocalSocket) {
        runQuietly { c.close() }
        conn = null
    }

    // ── 流面 ──

    override fun getInputStream(): InputStream {
        val c = requireConnected()
        return inStream ?: synchronized(this) {
            inStream ?: UnixInputStream(c.inputStream).also { inStream = it }
        }
    }

    override fun getOutputStream(): OutputStream {
        val c = requireConnected()
        return outStream ?: synchronized(this) {
            outStream ?: UnixOutputStream(c.outputStream).also { outStream = it }
        }
    }

    /**
     * 读/写侧错误翻译:close 竞态 → SocketException("Socket is closed");
     * SO_RCVTIMEO/SO_SNDTIMEO 到期(EAGAIN)→ SocketTimeoutException(java.net.Socket 契约)。
     */
    private fun translateIo(e: IOException, isWrite: Boolean): IOException = when {
        closed.get() -> SocketException("Socket is closed").also { it.initCause(e) }

        isWrite && outputShutdown ->
            SocketException("Socket output is shutdown").also { it.initCause(e) }

        soTimeout > 0 && e.isWouldBlock() ->
            SocketTimeoutException(if (isWrite) "Write timed out" else "Read timed out")
                .also { it.initCause(e) }

        else -> e
    }

    private inner class UnixInputStream(private val raw: InputStream) : InputStream() {

        override fun read(): Int {
            if (inputShutdown) return -1
            return try {
                raw.read()
            } catch (e: IOException) {
                throw translateIo(e, isWrite = false)
            }
        }

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            // InputStream 契约:len==0 恒返回 0(即便已 shutdown/EOF)。
            if (off < 0 || len < 0 || len > b.size - off) throw IndexOutOfBoundsException()
            if (len == 0) return 0
            if (inputShutdown) return -1
            return try {
                raw.read(b, off, len)
            } catch (e: IOException) {
                throw translateIo(e, isWrite = false)
            }
        }

        override fun read(b: ByteArray): Int = read(b, 0, b.size)

        override fun available(): Int {
            if (inputShutdown) return 0
            return try {
                raw.available()
            } catch (e: IOException) {
                throw translateIo(e, isWrite = false)
            }
        }

        /** 关闭流 == 关闭整个 socket(同 LocalSocket 语义)。 */
        override fun close() = this@UnixSocket.close()
    }

    private inner class UnixOutputStream(private val raw: OutputStream) : OutputStream() {

        private fun checkOpen() {
            if (closed.get()) throw SocketException("Socket is closed")
            if (outputShutdown) throw SocketException("Socket output is shutdown")
        }

        override fun write(b: Int) {
            checkOpen()
            try {
                raw.write(b)
            } catch (e: IOException) {
                throw translateIo(e, isWrite = true)
            }
        }

        override fun write(b: ByteArray, off: Int, len: Int) {
            checkOpen()
            try {
                raw.write(b, off, len)
            } catch (e: IOException) {
                throw translateIo(e, isWrite = true)
            }
        }

        override fun write(b: ByteArray) = write(b, 0, b.size)

        override fun flush() {
            if (closed.get() || outputShutdown) return
            try {
                raw.flush()
            } catch (e: IOException) {
                throw translateIo(e, isWrite = true)
            }
        }

        /** 关闭流 == 关闭整个 socket(同 LocalSocket 语义)。 */
        override fun close() = this@UnixSocket.close()
    }

    // ── 半关闭面(真实实现:Os.shutdown SHUT_RD/SHUT_WR) ──

    override fun shutdownInput() {
        val c = requireConnected()
        if (inputShutdown) return
        c.shutdownInput()
        inputShutdown = true
    }

    override fun shutdownOutput() {
        val c = requireConnected()
        if (outputShutdown) return
        c.shutdownOutput()
        outputShutdown = true
    }

    // ── 状态面(close 后 connected/bound 保持,同 java.net.Socket) ──

    override fun isConnected(): Boolean = connected

    override fun isBound(): Boolean = bound

    override fun isClosed(): Boolean = closed.get()

    override fun isInputShutdown(): Boolean = inputShutdown

    override fun isOutputShutdown(): Boolean = outputShutdown

    // ── 地址/端口面(AF_UNIX 无 InetAddress/端口语义) ──

    override fun getRemoteSocketAddress(): SocketAddress? = remote

    override fun getLocalSocketAddress(): SocketAddress? = localBound

    override fun getInetAddress(): InetAddress? = null

    override fun getLocalAddress(): InetAddress? = null

    override fun getPort(): Int = -1

    override fun getLocalPort(): Int = -1

    override fun getChannel(): SocketChannel? = null

    // ── 选项面 ──

    /**
     * 边界:底层 SO_TIMEOUT 实为 SO_RCVTIMEO + SO_SNDTIMEO(LocalSocketImpl
     * .setOption),读、写都受影响;超时经包装流翻译为 SocketTimeoutException。
     */
    override fun setSoTimeout(timeout: Int) {
        if (timeout < 0) throw IllegalArgumentException("timeout 不得为负: $timeout")
        soTimeout = timeout
        conn?.soTimeout = timeout
    }

    override fun getSoTimeout(): Int = soTimeout

    override fun setReceiveBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size 须为正: $size")
        receiveBufferSize = size
        conn?.receiveBufferSize = size
    }

    override fun getReceiveBufferSize(): Int = receiveBufferSize ?: conn?.receiveBufferSize ?: 0

    override fun setSendBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size 须为正: $size")
        sendBufferSize = size
        conn?.sendBufferSize = size
    }

    override fun getSendBufferSize(): Int = sendBufferSize ?: conn?.sendBufferSize ?: 0

    /** 真实 setsockopt(SOL_SOCKET, SO_LINGER);未建 fd 时暂存并在 connect/bind 后下发。 */
    override fun setSoLinger(on: Boolean, linger: Int) {
        if (closed.get()) throw SocketException("Socket is closed")
        if (on && linger < 0) {
            throw IllegalArgumentException("invalid value for SO_LINGER: $linger")
        }
        val seconds = if (on) linger else 0
        try {
            conn?.fileDescriptor?.setSoLinger(on, seconds)
        } catch (e: IOException) {
            throw SocketException("setsockopt(SO_LINGER) failed: ${e.message}").also {
                it.initCause(e)
            }
        }
        soLinger = if (on) linger else -1
    }

    /** -1 = 关闭;>= 0 = linger 秒数。 */
    override fun getSoLinger(): Int = soLinger

    /**
     * 真实 setsockopt(SOL_SOCKET/SO_KEEPALIVE 为内核通用项,任意族接受),
     * 但对 AF_UNIX 无保活探测语义,仅为存储标志。
     */
    override fun setKeepAlive(on: Boolean) {
        keepAlive = on
        conn?.fileDescriptor?.setSockOpt(OsConstants.SO_KEEPALIVE, if (on) 1 else 0)
    }

    override fun getKeepAlive(): Boolean = keepAlive

    /** 真实 setsockopt,但 SO_REUSEADDR 对 AF_UNIX 无实际效果(内核忽略)。 */
    override fun setReuseAddress(on: Boolean) {
        reuseAddress = on
        conn?.fileDescriptor?.setSockOpt(OsConstants.SO_REUSEADDR, if (on) 1 else 0)
    }

    override fun getReuseAddress(): Boolean = reuseAddress

    /** AF_UNIX 无 TCP_NODELAY:no-op(OkHttp 会调用,不得抛)。 */
    override fun setTcpNoDelay(on: Boolean) {}

    override fun getTcpNoDelay(): Boolean = false

    /** AF_UNIX 无 IP ToS:仅存储并做取值校验。 */
    override fun setTrafficClass(tc: Int) {
        if (tc !in 0..255) throw IllegalArgumentException("tc 越界: $tc")
        trafficClass = tc
    }

    override fun getTrafficClass(): Int = trafficClass

    override fun setPerformancePreferences(connectionTime: Int, latency: Int, bandwidth: Int) {
        // 无底层对应:按通用 Socket 实现惯例,存储即忽略。
    }

    /** 边界:LocalSocketImpl.sendUrgentData 未实现("not impled")。 */
    override fun sendUrgentData(data: Int): Unit = throw SocketException("AF_UNIX 不支持 urgent data")

    /** AF_UNIX 无带外数据:开启即拒绝。 */
    override fun setOOBInline(on: Boolean) {
        if (on) throw SocketException("AF_UNIX 不支持 OOB data")
    }

    override fun getOOBInline(): Boolean = false

    // ── AF_UNIX 扩展面(非 java.net.Socket 覆盖,均为 LocalSocket 真实能力) ──

    /** 当前 fd(未连接/已关闭为 null)。 */
    val fileDescriptor: FileDescriptor?
        get() = conn?.fileDescriptor

    /**
     * 安排随【下一次写】发送的 fd 组(SCM_RIGHTS)。
     * 边界:AOSP JNI 发送后【不会】清除该字段——若只发一次,
     * 写完应调用 setFileDescriptorsForSend(null)。
     */
    @Throws(IOException::class)
    fun setFileDescriptorsForSend(fds: Array<FileDescriptor>?) {
        requireConnected().setFileDescriptorsForSend(fds)
    }

    /**
     * 取走最近一次读操作捎带的 fd 组(取走后置空,直到下一组到达)。
     * 仅能在读到普通数据之后返回非 null。
     */
    @Throws(IOException::class)
    fun getAncillaryFileDescriptors(): Array<FileDescriptor>? =
        requireConnected().ancillaryFileDescriptors

    /** 对端进程凭据(pid/uid/gid;SO_PEERCRED),仅已连接 socket 有效。 */
    @Throws(IOException::class)
    fun getPeerCredentials(): Credentials = requireConnected().peerCredentials

    /** 查询内核发送队列中尚未被对端读取的字节数(`ioctl(TIOCOUTQ)`)，仅已连接 socket 有效。 */
    @Throws(IOException::class)
    fun pendingOutputBytes(): Int {
        val fd = requireConnected().fileDescriptor
            ?: throw SocketException("Socket is closed")
        return fd.ioctlInt(LibC.TIOCOUTQ)
    }

    // ── 关闭面 ──

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val c = conn ?: return
        if (connected) {
            // 直接关闭底层半通道；公开 shutdown 方法在 closed=true
            // 后会拒绝执行，不能用于这里的收口。
            runQuietly { c.shutdownInput() }
            runQuietly { c.shutdownOutput() }
        }
        c.close()
    }

    override fun toString(): String =
        "UnixSocket[remote=$remote, local=$localBound, connected=$connected, closed=${closed.get()}]"
}
