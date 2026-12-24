package com.github.asl.foundation.io

import android.content.Context
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.system.ErrnoException
import android.system.OsConstants
import android.util.Log
import com.github.asl.foundation.bindings.ErofsEntryType
import com.github.asl.foundation.bindings.ErofsException
import com.github.asl.foundation.bindings.NativeErofsArchive
import com.github.asl.foundation.bindings.NativeErofsFile
import com.github.asl.foundation.os.AppGlobals
import com.github.asl.foundation.split.ApkServiceLoader
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.nio.Buffer
import java.nio.ByteBuffer
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Host-side read-only reader for uncompressed EROFS images stored in APK/Split `assets/`
 * (`ZIP_STORED`) or any sliced file descriptor, backed by `libasl.foundation.jni.so` (`erofs-rs`).
 *
 * Exposes streaming reads ([openEntryStream]) and cached offset-0 mappable FDs
 * ([getSharedEntryFd] / [dupEntryFd]) via AppFuse + APK-fingerprinted fallback staging.
 */
class ErofsArchive private constructor(
    private val native: NativeErofsArchive,
    private val archiveId: String,
    private val versionFingerprint: String,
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
    class IoException(val errno: Int, message: String, cause: Throwable? = null) :
        IOException(message, cause)

    private val sharedFds = ConcurrentHashMap<String, CompletableFuture<ParcelFileDescriptor>>()
    private val reportedFallback = AtomicBoolean()
    private val closed = AtomicBoolean()

    @Throws(IOException::class)
    fun exists(path: String): Boolean = try {
        stat(path)
        true
    } catch (_: FileNotFoundException) {
        false
    } catch (error: IoException) {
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

    /** Opens a sequential [InputStream] over a regular file entry without AppFuse overhead. */
    @Throws(IOException::class)
    fun openEntryStream(path: String): InputStream {
        ensureOpen("openEntryStream($path)")
        val file = callActive("openEntryStream($path)") { native.openFile(path) }
        return ErofsEntryInputStream(file, path)
    }

    /**
     * Returns a process-cached, offset-0 mappable read-only [ParcelFileDescriptor] for regular
     * file [path]. Callers MUST NOT close the returned descriptor directly (use [dupEntryFd] when
     * an owned closeable handle is needed).
     */
    @Throws(IOException::class)
    fun getSharedEntryFd(
        path: String,
        context: Context = AppGlobals.application,
    ): ParcelFileDescriptor {
        ensureOpen("getSharedEntryFd($path)")
        val normalized = normalizeEntryPath(path)
        sharedFds[normalized]?.let { return awaitEntry(normalized, it) }
        val pending = CompletableFuture<ParcelFileDescriptor>()
        val existing = sharedFds.putIfAbsent(normalized, pending)
        if (existing != null) return awaitEntry(normalized, existing)
        return createSharedEntry(normalized, context, pending)
    }

    /** Returns an independent `dup()` of [getSharedEntryFd] safe for callers to `.use {}` / close. */
    @Throws(IOException::class)
    fun dupEntryFd(path: String, context: Context = AppGlobals.application): ParcelFileDescriptor =
        getSharedEntryFd(path, context).dup()

    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val entries = sharedFds.values.toList()
        sharedFds.clear()
        for (entry in entries) {
            entry.thenAccept { fd -> runQuietly { fd.close() } }
        }
        native.close()
    }

    // Must complete pending future and evict on any failure so concurrent waiters never hang.
    @Suppress("TooGenericExceptionCaught")
    private fun createSharedEntry(
        normalizedPath: String,
        context: Context,
        pending: CompletableFuture<ParcelFileDescriptor>,
    ): ParcelFileDescriptor {
        if (closed.get()) {
            sharedFds.remove(normalizedPath, pending)
            val error = IoException(ECANCELED, "getSharedEntryFd($normalizedPath): archive closed")
            pending.completeExceptionally(error)
            throw error
        }
        return try {
            val created = openEntryProxyFd(normalizedPath, context)
            if (closed.get()) {
                runQuietly { created.close() }
                sharedFds.remove(normalizedPath, pending)
                val error = IoException(
                    ECANCELED,
                    "getSharedEntryFd($normalizedPath): archive closed",
                )
                pending.completeExceptionally(error)
                throw error
            }
            pending.complete(created)
            created
        } catch (error: Throwable) {
            sharedFds.remove(normalizedPath, pending)
            pending.completeExceptionally(error)
            throw error
        }
    }

    private fun openEntryProxyFd(normalizedPath: String, context: Context): ParcelFileDescriptor {
        check(versionFingerprint.isNotEmpty()) {
            "versionFingerprint is required to open a cached proxy FD for $archiveId/$normalizedPath"
        }
        val appContext = context.applicationContext ?: context
        val extractor = callActive("openFile($normalizedPath)") { native.openFile(normalizedPath) }
        return extractor.use { file ->
            val size = file.size().toLong()
            try {
                ProxyAssetFds.openMappableProxyFd(
                    context = appContext,
                    cacheSubdir = ENTRY_FD_CACHE_SUBDIR,
                    versionFingerprint = versionFingerprint,
                    cacheKey = normalizedPath,
                    size = size,
                    requireSharedMapping = false,
                    openCallback = {
                        val proxyFile = callActive("openFile($normalizedPath)") {
                            native.openFile(normalizedPath)
                        }
                        ErofsEntryCallback(proxyFile, size, normalizedPath)
                    },
                    extractTo = { dst ->
                        callActive("extractTo($normalizedPath)") {
                            file.extractToFd(dst.fd).toLong()
                        }
                    },
                    cacheScope = ProxyAssetFds.sha256Hex(archiveId),
                    onFallback = { cause ->
                        if (reportedFallback.compareAndSet(false, true)) {
                            Log.i(
                                TAG,
                                "AppFuse 不可用或拒绝只读映射，改用 cache 缓存副本: " +
                                    "$archiveId/$normalizedPath (errno=${cause.errno})",
                            )
                        }
                    },
                )
            } catch (error: ErrnoException) {
                throw IoException(
                    error.errno,
                    "openEntryProxyFd($archiveId/$normalizedPath) failed (errno=${error.errno})",
                    error,
                )
            }
        }
    }

    // Unwraps CompletableFuture's ExecutionException directly to its original cause.
    @Suppress("SwallowedException")
    private fun awaitEntry(
        path: String,
        future: CompletableFuture<ParcelFileDescriptor>,
    ): ParcelFileDescriptor = try {
        future.get()
    } catch (error: ExecutionException) {
        when (val cause = error.cause) {
            is IOException -> throw cause
            is RuntimeException -> throw cause
            is Error -> throw cause
            else -> throw IOException("getSharedEntryFd($path) failed", cause ?: error)
        }
    } catch (error: InterruptedException) {
        Thread.currentThread().interrupt()
        throw IoException(EINTR, "getSharedEntryFd($path) interrupted", error)
    }

    private fun ensureOpen(op: String) {
        if (closed.get()) throw IoException(EBADF, "$op: archive is closed")
    }

    private inline fun <T> callActive(op: String, block: () -> T): T = try {
        callNative(op, block)
    } catch (error: IllegalStateException) {
        if (closed.get()) throw IoException(EBADF, "$op: archive is closed", error)
        throw error
    }

    private class ErofsEntryCallback(
        private val file: NativeErofsFile,
        private val entrySize: Long,
        private val entryPath: String,
    ) : ProxyFileDescriptorCallback() {
        private val stagingLock = Any()
        private var stagingBuffer: ByteBuffer? = null

        override fun onGetSize(): Long = entrySize

        override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
            if (offset < 0L) throw ErrnoException("pread erofs $entryPath", OsConstants.EINVAL)
            if (size <= 0 || offset >= entrySize) return 0
            return synchronized(stagingLock) {
                val staged = ensureBuffer(size)
                val view: Buffer = staged
                view.clear()
                view.limit(size)
                val read = try {
                    file.readAt(offset.toULong(), staged).toInt()
                } catch (error: ErofsException.Io) {
                    throw ErrnoException(
                        "pread erofs $entryPath offset=$offset size=$size",
                        error.errno,
                        error,
                    )
                } catch (error: ErofsException) {
                    throw ErrnoException(
                        "pread erofs $entryPath offset=$offset size=$size",
                        OsConstants.EIO,
                        error,
                    )
                }
                if (read > 0) {
                    view.position(0)
                    view.limit(read)
                    staged.get(data, 0, read)
                }
                read
            }
        }

        override fun onRelease() {
            file.close()
        }

        private fun ensureBuffer(minCapacity: Int): ByteBuffer {
            val current = stagingBuffer
            if (current != null && current.capacity() >= minCapacity) return current
            val allocated = ByteBuffer.allocateDirect(maxOf(minCapacity, INITIAL_STAGING_BYTES))
            stagingBuffer = allocated
            return allocated
        }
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
            if (closed.get()) throw IoException(EBADF, "read($entryPath): stream closed")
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
            if (closed.get()) throw IoException(EBADF, "skip($entryPath): stream closed")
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
        private const val TAG = "ErofsArchive"
        private const val ENTRY_FD_CACHE_SUBDIR = "erofs-entry-fd"
        private const val INITIAL_STAGING_BYTES = 128 * 1024
        private const val STREAM_BUFFER_BYTES = 64 * 1024
        private const val EINTR = 4
        private const val EIO = 5
        private const val EBADF = 9
        private const val ENOTDIR = 20
        private const val EISDIR = 21
        private const val ECANCELED = 125

        /** Opens uncompressed `ZIP_STORED` [assetName] in APK or installed Split APK `assets/`. */
        @Throws(IOException::class)
        fun openAsset(
            assetName: String,
            context: Context = ApkServiceLoader.freshPackageContext(),
        ): ErofsArchive {
            validateAssetName(assetName)
            return context.assets.openFd(assetName).use { afd ->
                open(
                    source = afd.parcelFileDescriptor,
                    startOffset = afd.startOffset,
                    length = afd.length,
                    archiveId = "asset:$assetName",
                )
            }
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
            versionFingerprint: String? = null,
        ): ErofsArchive {
            require(archiveId.isNotEmpty() && '\u0000' !in archiveId) {
                "Invalid archiveId: $archiveId"
            }
            require(startOffset >= 0L) { "Negative startOffset: $startOffset" }
            require(length >= 0L) { "Negative length: $length" }
            val resolvedFingerprint = versionFingerprint ?: source.fileDescriptor?.let { fd ->
                try {
                    ProxyAssetFds.fdSliceFingerprint(fd, startOffset, length)
                } catch (error: ErrnoException) {
                    throw IoException(error.errno, "fstat failed for $archiveId", error)
                }
            }.orEmpty()
            val handle = callNative("open($archiveId, offset=$startOffset, length=$length)") {
                NativeErofsArchive.openFdSlice(
                    source.fd,
                    startOffset.toULong(),
                    length.toULong(),
                )
            }
            return ErofsArchive(handle, archiveId, resolvedFingerprint)
        }

        private fun validateAssetName(name: String) {
            require(
                '\u0000' !in name && name.split('/').all {
                    it.isNotEmpty() && it != "." && it != ".."
                },
            ) {
                "Invalid asset name: $name"
            }
        }

        private fun normalizeEntryPath(rawPath: String): String {
            require(rawPath.isNotEmpty() && '\u0000' !in rawPath) {
                "Invalid EROFS entry path: $rawPath"
            }
            if (rawPath.endsWith('/') || rawPath == "." || rawPath.endsWith("/.")) {
                throw IoException(ENOTDIR, "getSharedEntryFd($rawPath) is not a regular file")
            }
            val segments = rawPath.split('/').filter { it.isNotEmpty() && it != "." }
            require(segments.isNotEmpty()) { "EROFS entry path refers to root directory: $rawPath" }
            return segments.joinToString("/")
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
            throw IoException(EISDIR, "$op: ${error.path} is not a regular file", error)
        } catch (error: ErofsException.NotADirectory) {
            throw IoException(ENOTDIR, "$op: ${error.path} is not a directory", error)
        } catch (error: ErofsException.Corrupt) {
            throw IoException(EIO, "$op: ${error.detail}", error)
        } catch (error: ErofsException.Io) {
            throw IoException(error.errno, "$op: ${error.detail}", error)
        }
    }
}
