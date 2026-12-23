package com.github.asl.foundation.io

import android.os.ParcelFileDescriptor
import com.github.asl.foundation.bindings.NativeSeekableZstd
import com.github.asl.foundation.bindings.SeekableZstdException
import java.io.IOException
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.ReadOnlyBufferException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Random-access reader for Zstd Seekable Format archives stored inside a sliced file descriptor
 * (such as an uncompressed APK [android.content.res.AssetFileDescriptor]), backed by
 * `libasl.foundation.jni.so` + `libzstd.so`.
 */
class SeekableZstdReader private constructor(private val native: NativeSeekableZstd) :
    AutoCloseable {
    private val stagingLock = Any()
    private val closed = AtomicBoolean()
    private var stagingBuffer: ByteBuffer? = null

    val uncompressedSize: Long = native.uncompressedSize().toLong()

    /**
     * Reads decompressed bytes starting at logical [offset] directly into [dst] (zero-copy when
     * [dst] is direct). Returns bytes read (`0` at or beyond EOF).
     */
    @Throws(IOException::class)
    fun readAt(offset: Long, dst: ByteBuffer): Int {
        require(offset >= 0L) { "Negative offset: $offset" }
        if (dst.isReadOnly) throw ReadOnlyBufferException()
        if (closed.get()) throw IoException(EBADF, "readAt($offset): reader is closed")
        if (!dst.hasRemaining()) return 0
        return if (dst.isDirect) {
            val count = callActive("readAt($offset)") {
                native.readAt(offset.toULong(), dst).toInt()
            }
            if (count > 0) {
                val view: Buffer = dst
                view.position(view.position() + count)
            }
            count
        } else {
            val count = readViaStaging(offset, dst.remaining()) { staged, n ->
                val view: Buffer = staged
                view.position(0)
                view.limit(n)
                dst.put(staged)
            }
            count
        }
    }

    /**
     * Reads up to [size] decompressed bytes starting at logical [offset] into [data] starting at
     * index 0, reusing an internal direct staging buffer. Returns bytes read (`0` at or beyond EOF).
     */
    @Throws(IOException::class)
    fun readAt(offset: Long, data: ByteArray, size: Int): Int {
        require(offset >= 0L) { "Negative offset: $offset" }
        require(size in 0..data.size) { "Invalid size $size for buffer of length ${data.size}" }
        if (closed.get()) throw IoException(EBADF, "readAt($offset): reader is closed")
        if (size == 0) return 0
        return readViaStaging(offset, size) { staged, n ->
            val view: Buffer = staged
            view.position(0)
            view.limit(n)
            staged.get(data, 0, n)
        }
    }

    /**
     * Sequentially decompresses the entire archive into [destination] without polluting the
     * random-access LRU cache. Returns total decompressed bytes written.
     */
    @Throws(IOException::class)
    fun decompressTo(destination: ParcelFileDescriptor): Long {
        if (closed.get()) throw IoException(EBADF, "decompressTo: reader is closed")
        return callActive("decompressTo") {
            native.decompressToFd(destination.fd).toLong()
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        native.close()
    }

    private inline fun readViaStaging(
        offset: Long,
        size: Int,
        copyOut: (ByteBuffer, Int) -> Unit,
    ): Int = synchronized(stagingLock) {
        val staged = ensureStagingBuffer(size)
        val view: Buffer = staged
        view.clear()
        view.limit(size)
        val count = callActive("readAt($offset)") {
            native.readAt(offset.toULong(), staged).toInt()
        }
        if (count > 0) {
            copyOut(staged, count)
        }
        count
    }

    private fun ensureStagingBuffer(minCapacity: Int): ByteBuffer {
        val current = stagingBuffer
        if (current != null && current.capacity() >= minCapacity) return current
        val allocated = ByteBuffer.allocateDirect(maxOf(minCapacity, INITIAL_STAGING_BYTES))
        stagingBuffer = allocated
        return allocated
    }

    private inline fun <T> callActive(op: String, block: () -> T): T = try {
        callNative(op, block)
    } catch (error: IllegalStateException) {
        // UniFFI throws IllegalStateException if a concurrent close() destroyed the handle.
        if (closed.get()) throw IoException(EBADF, "$op: reader is closed", error)
        throw error
    }

    /** Exception surfacing POSIX [errno] (when available) from native seekable zstd I/O. */
    class IoException(val errno: Int, message: String, cause: Throwable? = null) :
        IOException(message, cause)

    companion object {
        const val DEFAULT_CACHE_FRAMES = 4
        private const val INITIAL_STAGING_BYTES = 128 * 1024
        private const val EIO = 5
        private const val EBADF = 9

        /**
         * Opens a seekable zstd archive backed by the slice `[startOffset .. startOffset + length)`
         * of [source]. Duplicates the underlying FD immediately so callers may close [source].
         */
        @Throws(IOException::class)
        fun open(
            source: ParcelFileDescriptor,
            startOffset: Long,
            length: Long,
            cacheFrames: Int = DEFAULT_CACHE_FRAMES,
        ): SeekableZstdReader {
            require(startOffset >= 0L) { "Negative startOffset: $startOffset" }
            require(length >= 0L) { "Negative length: $length" }
            require(cacheFrames > 0) { "cacheFrames must be positive: $cacheFrames" }
            val handle = callNative("open(offset=$startOffset, length=$length)") {
                NativeSeekableZstd.open(
                    source.fd,
                    startOffset.toULong(),
                    length.toULong(),
                    cacheFrames.toUInt(),
                )
            }
            return SeekableZstdReader(handle)
        }

        private inline fun <T> callNative(op: String, block: () -> T): T = try {
            block()
        } catch (error: SeekableZstdException.InvalidArgument) {
            throw IllegalArgumentException("$op: ${error.detail}", error)
        } catch (error: SeekableZstdException.Corrupt) {
            throw IoException(EIO, "$op: ${error.detail}", error)
        } catch (error: SeekableZstdException.Io) {
            throw IoException(error.errno, "$op: ${error.detail}", error)
        }
    }
}
