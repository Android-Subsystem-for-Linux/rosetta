package com.github.asl.gobind

import com.sun.jna.Native
import com.sun.jna.Pointer
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.atomic.AtomicReferenceArray

/**
 * 4 KiB native call frame pooled across threads for zero-allocation `gobind` transfers.
 *
 * Layout (16-byte aligned, native byte order):
 * - `[0..7]`: `valOrLen` (64-bit scalar/handle or payload byte length)
 * - `[8..15]`: `heapPtr` (`0` for inline payload, or Go-allocated `C.malloc` address on overflow)
 * - `[16..4095]`: 4080-byte inline payload area reused sequentially for input and output
 *
 * Every frame is allocated with [Native.malloc] and released with [Native.free];
 * `ByteBuffer.allocateDirect` is never mixed with this allocator.
 */
class GoCallFrame private constructor(val addr: Long, val buf: ByteBuffer) {
    fun release() {
        buf.clear()
        val start = Thread.currentThread().hashCode() and (POOL_SIZE - 1)
        for (i in 0 until POOL_SIZE) {
            val idx = (start + i) and (POOL_SIZE - 1)
            if (pool.compareAndSet(idx, null, this)) {
                return
            }
        }
        Native.free(addr)
    }

    fun inlineAddr(): Long = addr + HEADER_SIZE

    fun inlineWriter(size: Int): GoBufferWriter {
        require(size in 0..INLINE_CAP) {
            "Inline payload size $size out of range 0..$INLINE_CAP"
        }
        buf.clear()
        buf.limit(HEADER_SIZE + size)
        buf.position(HEADER_SIZE)
        return GoBufferWriter(buf)
    }

    fun readScalar(): Long = buf.getLong(0)

    fun readPayloadLength(): Int = buf.getLong(0).toInt()

    fun readHeapPtr(): Long = buf.getLong(8)

    @PublishedApi
    internal inline fun <T> readPayload(
        freeOverflow: (Long) -> Unit,
        reader: (ByteBuffer) -> T,
    ): T {
        val len = readPayloadLength()
        val heapPtr = readHeapPtr()
        if (heapPtr == 0L) {
            return reader(inlinePayloadBuffer(len))
        }
        return try {
            reader(GoRuntime.wrapNativeBuffer(heapPtr, len))
        } finally {
            freeOverflow(heapPtr)
        }
    }

    @PublishedApi
    internal fun inlinePayloadBuffer(len: Int): ByteBuffer {
        if (len == 0) {
            return EMPTY_BUFFER
        }
        if (len < 0 || len > INLINE_CAP) {
            throw GoException("Invalid inline frame payload length: $len")
        }
        buf.clear()
        buf.limit(HEADER_SIZE + len)
        buf.position(HEADER_SIZE)
        return buf
    }

    companion object {
        const val FRAME_SIZE: Int = 4096
        const val HEADER_SIZE: Int = 16
        const val INLINE_CAP: Int = FRAME_SIZE - HEADER_SIZE

        private const val POOL_SIZE: Int = 8
        private val pool = AtomicReferenceArray<GoCallFrame?>(POOL_SIZE)

        internal val EMPTY_BUFFER: ByteBuffer = ByteBuffer.allocate(0)
            .asReadOnlyBuffer()
            .order(ByteOrder.nativeOrder())

        fun acquire(): GoCallFrame {
            val start = Thread.currentThread().hashCode() and (POOL_SIZE - 1)
            for (i in 0 until POOL_SIZE) {
                val idx = (start + i) and (POOL_SIZE - 1)
                val frame = pool.getAndSet(idx, null)
                if (frame != null) {
                    return frame
                }
            }
            return allocate()
        }

        inline fun <R> withWireInput(
            frame: GoCallFrame?,
            size: Int,
            write: (GoBufferWriter) -> Unit,
            call: (inAddr: Long, inLen: Int) -> R,
        ): R {
            require(size >= 0) { "Negative wire input size: $size" }
            if (size == 0) {
                return call(0L, 0)
            }
            if (size <= INLINE_CAP) {
                if (frame != null) {
                    write(frame.inlineWriter(size))
                    return call(frame.inlineAddr(), size)
                }
                val acquired = acquire()
                return try {
                    write(acquired.inlineWriter(size))
                    call(acquired.inlineAddr(), size)
                } finally {
                    acquired.release()
                }
            }
            val mem = allocNative(size)
            return try {
                write(GoBufferWriter(GoRuntime.wrapNativeBuffer(mem, size)))
                call(mem, size)
            } finally {
                freeNative(mem)
            }
        }

        @PublishedApi
        internal fun allocNative(size: Int): Long {
            val addr = Native.malloc(size.toLong())
            if (addr == 0L) {
                throw OutOfMemoryError("Native.malloc($size) failed")
            }
            return addr
        }

        @PublishedApi
        internal fun freeNative(addr: Long) {
            Native.free(addr)
        }

        @PublishedApi
        internal fun writeHeader(outFrame: Pointer, valOrLen: Long, heapPtr: Long) {
            outFrame.setLong(0L, valOrLen)
            outFrame.setLong(8L, heapPtr)
        }

        @PublishedApi
        internal inline fun writeOutPayload(
            outFrame: Pointer,
            status: Int,
            size: Int,
            allocOverflow: (Int) -> Long,
            freeOverflow: (Long) -> Unit,
            write: (GoBufferWriter) -> Unit,
        ): Int {
            require(size >= 0) { "Negative payload size: $size" }
            if (size == 0) {
                writeHeader(outFrame, 0L, 0L)
                return status
            }
            if (size <= INLINE_CAP) {
                val slice = outFrame
                    .getByteBuffer(HEADER_SIZE.toLong(), size.toLong())
                    .order(ByteOrder.nativeOrder())
                write(GoBufferWriter(slice))
                writeHeader(outFrame, size.toLong(), 0L)
                return status
            }
            val ptr = allocOverflow(size)
            try {
                write(GoBufferWriter(GoRuntime.wrapNativeBuffer(ptr, size)))
            } catch (t: Throwable) {
                freeOverflow(ptr)
                throw t
            }
            writeHeader(outFrame, size.toLong(), ptr)
            return status
        }

        internal fun writeOutBytes(
            outFrame: Pointer,
            status: Int,
            bytes: ByteArray,
            allocOverflow: (Int) -> Long,
            freeOverflow: (Long) -> Unit,
        ): Int {
            val len = bytes.size
            if (len == 0) {
                writeHeader(outFrame, 0L, 0L)
                return status
            }
            if (len <= INLINE_CAP) {
                outFrame.write(HEADER_SIZE.toLong(), bytes, 0, len)
                writeHeader(outFrame, len.toLong(), 0L)
                return status
            }
            val ptr = allocOverflow(len)
            try {
                Pointer(ptr).write(0L, bytes, 0, len)
            } catch (t: Throwable) {
                freeOverflow(ptr)
                throw t
            }
            writeHeader(outFrame, len.toLong(), ptr)
            return status
        }

        internal fun readLengthPrefixedUtf8(addr: Long): String {
            val len = Pointer(addr)
                .getByteBuffer(0L, 4L)
                .order(ByteOrder.nativeOrder())
                .getInt(0)
            return if (len > 0) readUtf8(wrapNativeBuffer(addr + 4L, len)) else ""
        }

        internal fun wrapNativeBuffer(addr: Long, len: Int): ByteBuffer {
            if (addr == 0L || len <= 0) return EMPTY_BUFFER
            return Pointer(addr).getByteBuffer(0L, len.toLong()).order(ByteOrder.nativeOrder())
        }

        internal fun wrapPointerBuffer(ptr: Pointer?, len: Int): ByteBuffer {
            if (ptr == null || Pointer.nativeValue(ptr) == 0L || len <= 0) return EMPTY_BUFFER
            return ptr.getByteBuffer(0L, len.toLong()).order(ByteOrder.nativeOrder())
        }

        internal fun readRawBytes(buf: ByteBuffer): ByteArray {
            val len = buf.remaining()
            if (len == 0) return ByteArray(0)
            val out = ByteArray(len)
            buf.get(out)
            return out
        }

        internal fun readUtf8(buf: ByteBuffer): String {
            val len = buf.remaining()
            if (len == 0) return ""
            val out = ByteArray(len)
            buf.get(out)
            return String(out, Charsets.UTF_8)
        }

        internal fun directBufferAddr(buf: ByteBuffer, paramName: String): Long {
            require(buf.isDirect) { "Parameter $paramName must be a direct ByteBuffer" }
            require(!buf.isReadOnly) { "Parameter $paramName must be a writable direct ByteBuffer" }
            if (buf.remaining() == 0) return 0L
            val base = Pointer.nativeValue(Native.getDirectBufferPointer(buf))
            require(base != 0L) { "Parameter $paramName has null direct buffer address" }
            return base + buf.position().toLong()
        }

        private fun allocate(): GoCallFrame {
            val addr = allocNative(FRAME_SIZE)
            return try {
                val buf = Pointer(addr)
                    .getByteBuffer(0L, FRAME_SIZE.toLong())
                    .order(ByteOrder.nativeOrder())
                GoCallFrame(addr, buf)
            } catch (t: Throwable) {
                Native.free(addr)
                throw t
            }
        }
    }
}
