package com.github.asl.foundation.io

import android.content.Context
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import com.github.asl.foundation.bindings.ErofsEntryType
import com.github.asl.foundation.bindings.ErofsException
import com.github.asl.foundation.bindings.NativeErofsArchive
import com.github.asl.foundation.bindings.NativeErofsFile
import com.github.asl.foundation.os.ProcessContext
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.channels.FileChannel
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Host-side read-only reader for uncompressed EROFS images resolved via [AssetSlices] or any
 * sliced file descriptor, backed by `libasl.foundation.jni.so` (`erofs-rs`).
 *
 * Exposes streaming reads ([openEntryStream]) and direct read-only [ByteBuffer] views
 * ([mapEntryByteBuffer]) backed by zero-copy `FileChannel.map` for flat extents.
 */
class ErofsArchive private constructor(
    private val native: NativeErofsArchive,
    private var sourceFd: ParcelFileDescriptor?,
) : AutoCloseable {
    enum class EntryType {
        FILE,
        DIRECTORY,
        SYMLINK,
        OTHER,
    }

    data class EntryStat(val type: EntryType, val size: Long, val mode: Int)

    data class DirEntry(val name: String, val type: EntryType, val size: Long, val mode: Int)

    /** Exception surfacing POSIX [errno] from native EROFS I/O. */
    class ErofsIoException(val errno: Int, message: String, cause: Throwable? = null) :
        IOException(message, cause)

    private val fdLock = Any()
    private val closed = AtomicBoolean()

    @Throws(IOException::class)
    fun exists(path: String): Boolean = try {
        stat(path)
        true
    } catch (_: FileNotFoundException) {
        false
    } catch (error: ErofsIoException) {
        if (error.errno == ENOTDIR) false else throw error
    }

    @Throws(IOException::class)
    fun stat(path: String): EntryStat {
        ensureOpen("stat($path)")
        val raw = callActive("stat($path)") { native.stat(path) }
        return EntryStat(
            type = mapEntryType(raw.entryType),
            size = raw.size.toLong(),
            mode = raw.mode.toInt(),
        )
    }

    @Throws(IOException::class)
    fun listDir(path: String): List<DirEntry> {
        ensureOpen("listDir($path)")
        return callActive("listDir($path)") { native.listDir(path) }.map { entry ->
            DirEntry(
                name = entry.name,
                type = mapEntryType(entry.entryType),
                size = entry.size.toLong(),
                mode = entry.mode.toInt(),
            )
        }
    }

    /** Opens a sequential [InputStream] over a regular file entry. */
    @Throws(IOException::class)
    fun openEntryStream(path: String): InputStream {
        ensureOpen("openEntryStream($path)")
        val file = callActive("openEntryStream($path)") { native.openFile(path) }
        return ErofsEntryInputStream(file, path)
    }

    /**
     * Returns a direct, read-only [ByteBuffer] containing the full contents of regular file [path].
     *
     * Maps the underlying host descriptor directly via `FileChannel.map(READ_ONLY, ...)` when
     * `erofs-rs` reports a contiguous `FLAT_PLAIN` or single-block `FLAT_INLINE` extent; otherwise
     * reads into a fresh direct buffer. The returned buffer always satisfies [ByteBuffer.isDirect].
     */
    @Throws(IOException::class)
    fun mapEntryByteBuffer(path: String): ByteBuffer {
        ensureOpen("mapEntryByteBuffer($path)")
        return callActive("mapEntryByteBuffer($path)") { native.openFile(path) }.use { file ->
            val size = file.size().toLong()
            val extent = file.flatExtent()
            val dupForMap = if (extent != null) {
                synchronized(fdLock) {
                    ensureOpen("mapEntryByteBuffer($path)")
                    sourceFd?.dup()
                }
            } else {
                null
            }
            if (extent != null && dupForMap != null) {
                return@use ParcelFileDescriptor.AutoCloseInputStream(dupForMap).use { input ->
                    input.channel.map(
                        FileChannel.MapMode.READ_ONLY,
                        extent.offset.toLong(),
                        extent.length.toLong(),
                    )
                }
            }
            readIntoDirectBuffer(file, path, size)
        }
    }

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val toClose = synchronized(fdLock) {
            sourceFd.also { sourceFd = null }
        }
        runQuietly { toClose?.close() }
        native.close()
    }

    private fun ensureOpen(op: String) {
        if (closed.get()) throw ErofsIoException(EBADF, "$op: archive is closed")
    }

    private inline fun <T> callActive(op: String, block: () -> T): T = try {
        callNative(op, block)
    } catch (error: IllegalStateException) {
        if (closed.get()) throw ErofsIoException(EBADF, "$op: archive is closed", error)
        throw error
    }

    private fun readIntoDirectBuffer(file: NativeErofsFile, path: String, size: Long): ByteBuffer {
        if (size > Int.MAX_VALUE.toLong()) {
            throw IOException("Entry $path exceeds ByteBuffer limit: $size bytes")
        }
        val targetLen = size.toInt()
        val direct = ByteBuffer.allocateDirect(targetLen)
        val view: Buffer = direct
        var offset = 0L
        while (offset < size) {
            view.position(offset.toInt())
            view.limit(targetLen)
            val count = callNative("read($path, offset=$offset)") {
                file.readAt(offset.toULong(), direct).toInt()
            }
            if (count == 0) {
                throw IOException("Unexpected EOF reading $path at $offset/$size")
            }
            offset += count.toLong()
        }
        view.position(0)
        view.limit(targetLen)
        return direct.asReadOnlyBuffer()
    }

    private class ErofsEntryInputStream(
        private val file: NativeErofsFile,
        private val entryPath: String,
    ) : InputStream() {
        private val totalSize: Long = file.size().toLong()
        private val closed = AtomicBoolean()
        private var position: Long = 0L
        private var buffer: ByteBuffer? = null

        override fun read(): Int {
            val single = ByteArray(1)
            val n = read(single, 0, 1)
            return if (n <= 0) -1 else single[0].toInt() and 0xFF
        }

        override fun read(b: ByteArray, off: Int, len: Int): Int {
            require(off >= 0 && len >= 0 && off <= b.size - len) {
                "Invalid offset=$off len=$len for buffer size=${b.size}"
            }
            if (closed.get()) throw ErofsIoException(EBADF, "read($entryPath): stream closed")
            if (len == 0) return 0
            if (position >= totalSize) return -1
            val chunk = minOf(len, STREAM_BUFFER_BYTES)
            val direct = buffer
                ?: ByteBuffer.allocateDirect(STREAM_BUFFER_BYTES).also { buffer = it }
            val view: Buffer = direct
            view.clear()
            view.limit(chunk)
            val count = callNative("read($entryPath, offset=$position)") {
                file.readAt(position.toULong(), direct).toInt()
            }
            if (count == 0) return -1
            view.position(0)
            view.limit(count)
            direct.get(b, off, count)
            position += count.toLong()
            return count
        }

        override fun skip(n: Long): Long {
            if (closed.get()) throw ErofsIoException(EBADF, "skip($entryPath): stream closed")
            if (n <= 0L || position >= totalSize) return 0L
            val delta = minOf(n, totalSize - position)
            position += delta
            return delta
        }

        override fun available(): Int {
            if (closed.get()) return 0
            return (totalSize - position).coerceAtMost(Int.MAX_VALUE.toLong()).toInt()
        }

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            file.close()
        }
    }

    companion object {
        private const val STREAM_BUFFER_BYTES = 64 * 1024

        // Literal POSIX errno constants keep host JVM unit tests independent of mockable_android_jar.
        private const val EIO = 5
        private const val EBADF = 9
        private const val ENOTDIR = 20
        private const val EISDIR = 21

        /** Opens logical EROFS image [imageName] resolved via [AssetSlices]. */
        @Throws(IOException::class)
        fun openAsset(
            imageName: String,
            context: Context = ProcessContext.application,
        ): ErofsArchive = try {
            AssetSlices.openErofsSlice(
                context = context,
                imageName = imageName,
            ).use { slice ->
                open(
                    source = slice.fd,
                    startOffset = slice.offset,
                    length = slice.length,
                    archiveId = "asset:$imageName",
                )
            }
        } catch (error: ErrnoException) {
            throw ErofsIoException(
                error.errno,
                "openAsset($imageName) failed (errno=${error.errno})",
                error,
            )
        }

        /**
         * Opens an uncompressed EROFS archive stored inside `[startOffset .. startOffset + length)`
         * of [source]. Duplicates the underlying FD immediately so callers may close [source].
         */
        @Throws(IOException::class)
        fun open(
            source: ParcelFileDescriptor,
            startOffset: Long,
            length: Long,
            archiveId: String,
        ): ErofsArchive {
            require(archiveId.isNotEmpty() && '\u0000' !in archiveId) {
                "Invalid archiveId: $archiveId"
            }
            require(startOffset >= 0L) { "Negative startOffset: $startOffset" }
            require(length >= 0L) { "Negative length: $length" }
            val dupSource = source.fileDescriptor?.let { source.dup() }
            return try {
                val handle = callNative("open($archiveId, offset=$startOffset, length=$length)") {
                    NativeErofsArchive.openFdSlice(
                        source.fd,
                        startOffset.toULong(),
                        length.toULong(),
                    )
                }
                ErofsArchive(handle, dupSource)
            } catch (error: Throwable) {
                runQuietly { dupSource?.close() }
                throw error
            }
        }

        private fun mapEntryType(type: ErofsEntryType): EntryType = when (type) {
            ErofsEntryType.FILE -> EntryType.FILE
            ErofsEntryType.DIRECTORY -> EntryType.DIRECTORY
            ErofsEntryType.SYMLINK -> EntryType.SYMLINK
            ErofsEntryType.OTHER -> EntryType.OTHER
        }

        private inline fun <T> callNative(op: String, block: () -> T): T = try {
            block()
        } catch (error: ErofsException.InvalidArgument) {
            throw IllegalArgumentException("$op: ${error.detail}", error)
        } catch (error: ErofsException.NotFound) {
            throw FileNotFoundException("$op: ${error.path}").apply { initCause(error) }
        } catch (error: ErofsException.NotAFile) {
            throw ErofsIoException(EISDIR, "$op: ${error.path} is not a regular file", error)
        } catch (error: ErofsException.NotADirectory) {
            throw ErofsIoException(ENOTDIR, "$op: ${error.path} is not a directory", error)
        } catch (error: ErofsException.Corrupt) {
            throw ErofsIoException(EIO, "$op: ${error.detail}", error)
        } catch (error: ErofsException.Io) {
            throw ErofsIoException(error.errno, "$op: ${error.detail}", error)
        }
    }
}
