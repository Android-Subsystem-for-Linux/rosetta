/*
 * UnixServerSocket.kt —— AF_UNIX 监听 socket(对标 java.net.ServerSocket;
 * 自研 junixsocket 替代,对标 AFUNIXServerSocket)。
 *
 * 实现边界(逐条核对过 AOSP 源码,main 与 oreo-mr1 一致):
 *
 *  - LocalServerSocket 的 listen backlog 硬编码 50(LISTEN_BACKLOG),
 *    无公开入口指定。Linux 重复 listen() 以后一次为准 → bind 时再
 *    Os.listen(fd, backlog) 一次,实现真实 backlog。
 *  - LocalServerSocket(fd) 不持有 fd(mFdCreatedInternally=false,
 *    close 无效果);fd 由 LocalSocket.bind 创建并持有 → close 只关
 *    LocalSocket 即可。又:LocalSocketImpl.getSockAddress() 从未实现
 *    (返回 null),故本地地址只能在 bind 时自存。
 *  - Os.accept 不感知 SO_RCVTIMEO:accept 前用 Os.poll(POLLIN) 与关闭唤醒
 *    管道协同等待,同时经 LibC.ioctlInt(FIONBIO, 1) 将监听 fd 设为非阻塞,
 *    防止 poll 返回后对端瞬断导致 accept 无限阻塞(EAGAIN/EWOULDBLOCK 自动重试)。
 *  - accept 串行化(acceptLock):避免多线程并发 accept 时 poll→accept
 *    之间的竞态(另一个线程抢走连接后本线程在 accept 上无限阻塞)。
 *
 * 注:FILESYSTEM 命名空间的 socket 文件在 close 后【不会】自动删除,
 * 重新 bind 前需自行 unlink。
 */
package com.github.asl.foundation

import android.net.LocalServerSocket
import android.net.LocalSocket
import android.os.Process
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import com.github.asl.compat.jna.LibC
import java.io.FileDescriptor
import java.io.IOException
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketAddress
import java.net.SocketException
import java.net.SocketTimeoutException
import java.nio.channels.ServerSocketChannel
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

class UnixServerSocket private constructor() : ServerSocket() {

    companion object {
        /** 与 LocalServerSocket 内部 LISTEN_BACKLOG 一致(AOSP 固定值)。 */
        private const val DEFAULT_BACKLOG = 50

        @JvmStatic
        fun newInstance(): UnixServerSocket = UnixServerSocket()
    }

    private class BoundState(
        val holder: LocalSocket,
        val server: LocalServerSocket,
        val wakeRead: FileDescriptor,
        val wakeWrite: FileDescriptor,
    ) {
        fun closeQuietly() {
            runQuietly { holder.close() }
            runQuietly { Os.close(wakeRead) }
            runQuietly { Os.close(wakeWrite) }
        }
    }

    /** 绑定后的监听 socket 与唤醒管道；生命周期由 activeAccepts 与 close() 协同回收。 */
    @Volatile
    private var state: BoundState? = null

    private var activeAccepts = 0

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

    private val closed = AtomicBoolean(false)
    private val acceptLock = Any()
    private val stateLock = Any()

    override fun bind(endpoint: SocketAddress?) = bind(endpoint, DEFAULT_BACKLOG)

    override fun bind(endpoint: SocketAddress?, backlog: Int) {
        if (endpoint == null) {
            throw SocketException("AF_UNIX 无匿名 bind 语义(必须显式命名地址)")
        }
        if (endpoint !is UnixAddress) {
            throw IllegalArgumentException("Unsupported address type: $endpoint")
        }
        synchronized(stateLock) {
            if (closed.get()) throw SocketException("Socket is closed")
            if (bound) throw SocketException("Socket is already bound")

            val holder = LocalSocket()
            var wakePipe: Array<FileDescriptor>? = null
            try {
                holder.bind(endpoint.address)
                val fd = holder.fileDescriptor
                    ?: throw SocketException("bind 后无 fd")
                // 内部 listen(50);Linux 重复 listen 以后一次为准 → 真实 backlog。
                val server = LocalServerSocket(fd)
                val effective = if (backlog <= 0) DEFAULT_BACKLOG else backlog
                if (effective != DEFAULT_BACKLOG) {
                    fd.listen(effective)
                }
                // 监听 fd 设为非阻塞，防止 poll 返回后对端瞬断导致 accept 无限阻塞。
                fd.ioctlInt(LibC.FIONBIO, 1)
                // SO_RCVBUF 设在监听 socket 上,且逐个应用到 accept 产物(见 accept)。
                receiveBufferSize?.let { holder.receiveBufferSize = it }
                if (reuseAddress) fd.setSockOpt(OsConstants.SO_REUSEADDR, 1)
                wakePipe = Os.pipe()
                state = BoundState(holder, server, wakePipe[0], wakePipe[1])
                local = endpoint
                bound = true
            } catch (t: Throwable) {
                runQuietly { holder.close() }
                wakePipe?.let { pipe ->
                    runQuietly { Os.close(pipe[0]) }
                    runQuietly { Os.close(pipe[1]) }
                }
                throw t
            }
        }
    }

    override fun accept(): Socket {
        if (!bound) throw SocketException("Socket is not bound")
        if (closed.get()) throw SocketException("Socket is closed")
        synchronized(acceptLock) {
            val boundState = synchronized(stateLock) {
                if (closed.get()) throw SocketException("Socket is closed")
                val st = state ?: throw SocketException("Socket is not bound")
                activeAccepts++
                st
            }
            try {
                val fd = boundState.holder.fileDescriptor
                    ?: throw SocketException("Socket is closed")
                val timeout = soTimeout
                val deadline = if (timeout > 0) {
                    System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeout.toLong())
                } else {
                    0L
                }
                while (true) {
                    awaitReadable(fd, boundState.wakeRead, timeout, deadline)
                    if (closed.get()) throw SocketException("Socket is closed")
                    val c = try {
                        boundState.server.accept()
                    } catch (e: IOException) {
                        if (closed.get()) {
                            throw SocketException("Socket is closed").also {
                                it.initCause(e)
                            }
                        }
                        if (e.isTransientAcceptError()) continue
                        throw e
                    }
                    if (closed.get()) {
                        runQuietly { c.close() }
                        throw SocketException("Socket is closed")
                    }
                    // 抽象 UDS 名字可被其他应用猜到；只接受本应用 UID。
                    val trusted = try {
                        c.peerCredentials.uid == Process.myUid()
                    } catch (_: IOException) {
                        false
                    }
                    if (!trusted) {
                        runQuietly { c.close() }
                        continue
                    }
                    val accepted = UnixSocket.accepted(
                        c,
                        local ?: throw SocketException("Socket is not bound"),
                    )
                    receiveBufferSize?.let {
                        runQuietly { accepted.receiveBufferSize = it }
                    }
                    return accepted
                }
            } finally {
                val toClose = synchronized(stateLock) {
                    activeAccepts--
                    if (activeAccepts == 0 && closed.get()) {
                        state.also { state = null }
                    } else {
                        null
                    }
                }
                toClose?.closeQuietly()
            }
        }
    }

    /**
     * SO_TIMEOUT = accept 超时:同时 poll 监听 fd 与关闭唤醒管道。
     * timeout=0 → waitMs=-1 零空载唤醒;close() 写唤醒管道立即返回 SocketException。
     */
    private fun awaitReadable(
        fd: FileDescriptor,
        wakeRead: FileDescriptor,
        timeout: Int,
        deadline: Long,
    ) {
        val listenPoll = StructPollfd().apply {
            this.fd = fd
            events = OsConstants.POLLIN.toShort()
        }
        val wakePoll = StructPollfd().apply {
            this.fd = wakeRead
            events = OsConstants.POLLIN.toShort()
        }
        val fds = arrayOf(listenPoll, wakePoll)
        while (true) {
            if (closed.get()) throw SocketException("Socket is closed")
            val waitMs = if (timeout > 0) {
                val remain = TimeUnit.NANOSECONDS.toMillis(deadline - System.nanoTime())
                if (remain <= 0) throw SocketTimeoutException("Accept timed out")
                remain.coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
            } else {
                -1
            }
            val n = try {
                Os.poll(fds, waitMs)
            } catch (e: ErrnoException) {
                if (e.errno == OsConstants.EINTR) continue // 信号打断:按剩余期限重试
                if (closed.get()) {
                    throw SocketException("Socket is closed").also { it.initCause(e) }
                }
                throw IOException(e.message, e)
            }
            if (n == 0) {
                if (timeout > 0 && System.nanoTime() >= deadline) {
                    throw SocketTimeoutException("Accept timed out")
                }
                continue
            }
            if (wakePoll.revents.toInt() != 0 || closed.get()) {
                throw SocketException("Socket is closed")
            }
            if (listenPoll.revents.toInt() and OsConstants.POLLNVAL != 0) {
                throw SocketException("Socket is closed")
            }
            // POLLIN/POLLERR/其他:交给紧随的 accept 得出真实结果。
            return
        }
    }

    override fun close() {
        val toClose = synchronized(stateLock) {
            if (!closed.compareAndSet(false, true)) return
            val st = state ?: return
            if (activeAccepts == 0) {
                state = null
                st
            } else {
                // 在锁内写入 1 字节唤醒阻塞中的 poll，并对监听 fd 执行 shutdown 唤醒可能正在执行的 accept；
                // 真正的 FD 关闭延迟到最后一个 accept 退出，消除跨线程 FD 复用竞态。
                runQuietly { Os.write(st.wakeWrite, byteArrayOf(1), 0, 1) }
                runQuietly {
                    st.holder.fileDescriptor?.let { Os.shutdown(it, OsConstants.SHUT_RDWR) }
                }
                null
            }
        }
        toClose?.closeQuietly()
    }

    override fun isClosed(): Boolean = closed.get()

    /** close 后保持 true(java.net.ServerSocket 语义)。 */
    override fun isBound(): Boolean = bound

    override fun getLocalSocketAddress(): SocketAddress? = local

    // AF_UNIX 无 InetAddress/端口语义。
    override fun getInetAddress(): InetAddress? = null

    override fun getLocalPort(): Int = -1

    override fun getChannel(): ServerSocketChannel? = null

    override fun setSoTimeout(timeout: Int) {
        if (timeout < 0) throw SocketException("timeout 不得为负: $timeout")
        soTimeout = timeout
    }

    override fun getSoTimeout(): Int = soTimeout

    /** 设于监听 socket,并逐个应用到 accept 产物。 */
    override fun setReceiveBufferSize(size: Int) {
        if (size <= 0) throw IllegalArgumentException("size 须为正: $size")
        synchronized(stateLock) {
            receiveBufferSize = size
            if (!closed.get()) state?.holder?.receiveBufferSize = size
        }
    }

    override fun getReceiveBufferSize(): Int = receiveBufferSize ?: synchronized(stateLock) {
        if (closed.get()) 0 else state?.holder?.receiveBufferSize ?: 0
    }

    /** 真实 setsockopt,但 SO_REUSEADDR 对 AF_UNIX 无实际效果(内核忽略)。 */
    override fun setReuseAddress(on: Boolean) {
        synchronized(stateLock) {
            reuseAddress = on
            if (!closed.get()) {
                state?.holder?.fileDescriptor?.setSockOpt(
                    OsConstants.SO_REUSEADDR,
                    if (on) 1 else 0,
                )
            }
        }
    }

    override fun getReuseAddress(): Boolean = reuseAddress

    override fun setPerformancePreferences(connectionTime: Int, latency: Int, bandwidth: Int) {
        // 无底层对应:按通用 ServerSocket 实现惯例,存储即忽略。
    }

    /** 监听 fd(未绑定/已关闭为 null)。 */
    val fileDescriptor: FileDescriptor?
        get() = if (closed.get()) null else state?.holder?.fileDescriptor

    override fun toString(): String = "UnixServerSocket[addr=$local, closed=${closed.get()}]"
}
