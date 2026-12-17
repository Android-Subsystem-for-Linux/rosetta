package com.github.asl.compat.jna

import com.sun.jna.LastErrorException
import com.sun.jna.Library
import com.sun.jna.Native
import com.sun.jna.NativeLong
import com.sun.jna.Pointer
import com.sun.jna.ptr.IntByReference
import java.io.IOException

/**
 * 经由 JNA 直连系统 `libc`（Android Bionic / Linux glibc），提供 Android 公开 SDK 未暴露的
 * `mmap`、`munmap`、`ioctl` 与 `setsockopt(SO_LINGER)` 最小封装，通过 `LastErrorException`
 * 在原生调用返回前线程安全地捕获 `errno`。
 */
object LibC {
    // Linux / Android ARM64 & x86_64 UAPI 常量（asm-generic/{mman-common,socket,ioctls}.h）。
    const val PROT_READ: Int = 1
    const val MAP_SHARED: Int = 1
    const val SOL_SOCKET: Int = 1
    const val SO_LINGER: Int = 13
    const val TIOCOUTQ: Int = 0x5411
    const val FIONBIO: Int = 0x5421

    private const val MAP_FAILED_ADDR: Long = -1L
    private const val LINGER_BYTES: Int = 8
    private const val UNSIGNED_INT_MASK: Long = 0xFFFFFFFFL
    private const val HEX_RADIX: Int = 16

    private interface NativeLibC : Library {
        @Throws(LastErrorException::class)
        fun mmap(
            addr: Pointer?,
            length: NativeLong,
            prot: Int,
            flags: Int,
            fd: Int,
            offset: NativeLong,
        ): Pointer?

        @Throws(LastErrorException::class)
        fun munmap(addr: Pointer, length: NativeLong): Int

        @Throws(LastErrorException::class)
        fun ioctl(fd: Int, request: NativeLong, arg: IntByReference): Int

        @Throws(LastErrorException::class)
        fun setsockopt(sockfd: Int, level: Int, optname: Int, optval: IntArray, optlen: Int): Int
    }

    private val libc: NativeLibC by lazy {
        Native.load("c", NativeLibC::class.java)
    }

    /** 映射 [fd] 从 [offset] 起的 [length] 字节区间；调用方须在不再访问映射视图后配对调用 [munmap]。 */
    @Throws(IOException::class)
    fun mmap(length: Long, prot: Int, flags: Int, fd: Int, offset: Long = 0L): Pointer {
        require(length > 0L) { "mmap length must be positive: $length" }
        require(fd >= 0) { "mmap fd must be non-negative: $fd" }
        require(offset >= 0L) { "mmap offset must be non-negative: $offset" }
        val address = try {
            libc.mmap(null, NativeLong(length), prot, flags, fd, NativeLong(offset))
        } catch (e: LastErrorException) {
            throw IOException(
                "mmap(fd=$fd, length=$length, offset=$offset) failed: errno=${e.errorCode}",
                e,
            )
        }
        if (address == null || Pointer.nativeValue(address) == MAP_FAILED_ADDR) {
            throw IOException("mmap(fd=$fd, length=$length, offset=$offset) returned MAP_FAILED")
        }
        return address
    }

    /** 解除由 [mmap] 建立的映射区间。 */
    @Throws(IOException::class)
    fun munmap(address: Pointer, length: Long) {
        require(length > 0L) { "munmap length must be positive: $length" }
        val rc = try {
            libc.munmap(address, NativeLong(length))
        } catch (e: LastErrorException) {
            throw IOException(
                "munmap(address=$address, length=$length) failed: errno=${e.errorCode}",
                e,
            )
        }
        if (rc != 0) {
            throw IOException("munmap(address=$address, length=$length) failed: rc=$rc")
        }
    }

    /** 以单个整型指针参数执行 `ioctl(fd, request, &arg)`，返回调用后的整型值（兼容输入/输出型请求）。 */
    @Throws(IOException::class)
    fun ioctlInt(fd: Int, request: Int, value: Int = 0): Int {
        require(fd >= 0) { "ioctl fd must be non-negative: $fd" }
        val arg = IntByReference(value)
        val rc = try {
            libc.ioctl(fd, NativeLong(request.toLong() and UNSIGNED_INT_MASK), arg)
        } catch (e: LastErrorException) {
            val hex = request.toUInt().toString(HEX_RADIX)
            throw IOException("ioctl(fd=$fd, request=0x$hex) failed: errno=${e.errorCode}", e)
        }
        if (rc < 0) {
            val hex = request.toUInt().toString(HEX_RADIX)
            throw IOException("ioctl(fd=$fd, request=0x$hex) failed: rc=$rc")
        }
        return arg.value
    }

    /** 调用 `setsockopt(fd, SOL_SOCKET, SO_LINGER, ...)` 设置 `struct linger { l_onoff, l_linger }`。 */
    @Throws(IOException::class)
    fun setsockoptLinger(fd: Int, onOff: Boolean, lingerSeconds: Int) {
        require(fd >= 0) { "setsockopt fd must be non-negative: $fd" }
        require(!onOff || lingerSeconds >= 0) {
            "SO_LINGER seconds must be non-negative when enabled: $lingerSeconds"
        }
        val optval = intArrayOf(if (onOff) 1 else 0, if (onOff) lingerSeconds else 0)
        val rc = try {
            libc.setsockopt(fd, SOL_SOCKET, SO_LINGER, optval, LINGER_BYTES)
        } catch (e: LastErrorException) {
            throw IOException(
                "setsockopt(fd=$fd, SO_LINGER, onOff=$onOff, linger=$lingerSeconds) failed: " +
                    "errno=${e.errorCode}",
                e,
            )
        }
        if (rc != 0) {
            throw IOException(
                "setsockopt(fd=$fd, SO_LINGER, onOff=$onOff, linger=$lingerSeconds) failed: rc=$rc",
            )
        }
    }
}
