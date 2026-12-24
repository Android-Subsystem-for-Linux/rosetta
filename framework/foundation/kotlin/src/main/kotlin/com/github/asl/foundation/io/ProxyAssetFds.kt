package com.github.asl.foundation.io

import android.content.Context
import android.content.pm.PackageManager
import android.content.res.AssetFileDescriptor
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.os.storage.StorageManager
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.asl.foundation.os.QueuedWork
import java.io.File
import java.io.FileDescriptor
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.io.IOException
import java.io.InterruptedIOException
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Shared AppFuse proxy, single-flight FD [Pool], and slice-fingerprinted persistent staging
 * primitive for read-only offset-0 mappable file descriptors (used by `:boss` `AssetFileProvider`
 * and host [ErofsArchive] entry FDs).
 */
object ProxyAssetFds {
    private const val TAG = "ProxyAssetFds"
    private const val FINGERPRINT_HEX_LEN = 32

    // These errnos mean AppFuse lacks the permission or capability on this device/policy,
    // not that the underlying asset is unreadable; anything else stays a hard error.
    val APPFUSE_UNAVAILABLE: Set<Int> = setOf(
        OsConstants.EACCES,
        OsConstants.EPERM,
        OsConstants.ENODEV,
        OsConstants.EOPNOTSUPP,
        OsConstants.ENOSYS,
    )

    private val reportedFallbacks = ConcurrentHashMap.newKeySet<String>()

    /**
     * Thread-safe single-flight cache of shared read-only [ParcelFileDescriptor]s.
     * Failed creations are evicted so later callers retry; [close] closes published and in-flight
     * descriptors without blocking waiters.
     */
    class Pool : AutoCloseable {
        private val entries = ConcurrentHashMap<String, CompletableFuture<ParcelFileDescriptor>>()
        private val closed = AtomicBoolean()

        /** Returns the cached FD for [key] (creating it once under single-flight coordination). */
        @Suppress("TooGenericExceptionCaught")
        @Throws(IOException::class)
        fun getOrOpen(key: String, create: () -> ParcelFileDescriptor): ParcelFileDescriptor {
            if (closed.get()) throw IOException("FD pool closed: $key")
            entries[key]?.let { return awaitEntry(key, it) }
            val pending = CompletableFuture<ParcelFileDescriptor>()
            val existing = entries.putIfAbsent(key, pending)
            if (existing != null) return awaitEntry(key, existing)
            if (closed.get()) {
                entries.remove(key, pending)
                val error = IOException("FD pool closed: $key")
                pending.completeExceptionally(error)
                throw error
            }
            return try {
                val created = create()
                if (closed.get()) {
                    runQuietly { created.close() }
                    entries.remove(key, pending)
                    val error = IOException("FD pool closed: $key")
                    pending.completeExceptionally(error)
                    throw error
                }
                pending.complete(created)
                created
            } catch (error: Throwable) {
                entries.remove(key, pending)
                pending.completeExceptionally(error)
                throw error
            }
        }

        /** Returns an independent `dup()` of [getOrOpen] safe for callers to close. */
        @Throws(IOException::class)
        fun dup(key: String, create: () -> ParcelFileDescriptor): ParcelFileDescriptor =
            getOrOpen(key, create).dup()

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            val snapshot = entries.values.toList()
            entries.clear()
            for (entry in snapshot) {
                entry.thenAccept { fd -> runQuietly { fd.close() } }
            }
        }

        // Unwraps CompletableFuture's ExecutionException directly to its original cause.
        @Suppress("SwallowedException")
        private fun awaitEntry(
            key: String,
            future: CompletableFuture<ParcelFileDescriptor>,
        ): ParcelFileDescriptor = try {
            future.get()
        } catch (error: ExecutionException) {
            when (val cause = error.cause) {
                is IOException -> throw cause
                is ErrnoException -> throw cause
                is RuntimeException -> throw cause
                is Error -> throw cause
                else -> throw IOException("Opening shared FD for $key failed", cause ?: error)
            }
        } catch (error: InterruptedException) {
            Thread.currentThread().interrupt()
            throw InterruptedIOException("Opening shared FD for $key interrupted").apply {
                initCause(error)
            }
        }
    }

    /** Validates a relative APK asset path (no empty, `.`, `..`, or NUL segments). */
    fun validateAssetName(name: String) {
        require(
            '\u0000' !in name && name.split('/').all {
                it.isNotEmpty() && it != "." && it != ".."
            },
        ) {
            "Invalid asset name: $name"
        }
    }

    /**
     * Opens an uncompressed `ZIP_STORED` APK/Split asset FD, refreshing `AssetManager` via
     * [Context.createPackageContext] once on [FileNotFoundException] to pick up hot-installed splits.
     */
    @Throws(IOException::class)
    fun openAssetFd(context: Context, assetName: String): AssetFileDescriptor {
        validateAssetName(assetName)
        return try {
            context.assets.openFd(assetName)
        } catch (notFound: FileNotFoundException) {
            val pkg = context.packageName ?: throw notFound
            val refreshed = try {
                context.createPackageContext(pkg, 0)
            } catch (_: PackageManager.NameNotFoundException) {
                throw notFound
            }
            refreshed.assets.openFd(assetName)
        }
    }

    /**
     * Opens an uncompressed `ZIP_STORED` APK/Split asset as an offset-0 mappable read-only FD
     * backed by AppFuse `pread`, falling back to `<cacheDir>/<cacheSubdir>/<scope>/<sliceFp>/`.
     */
    @Throws(IOException::class, ErrnoException::class)
    fun openAssetSliceFd(
        context: Context,
        assetName: String,
        cacheSubdir: String,
        requireSharedMapping: Boolean,
    ): ParcelFileDescriptor {
        val afd = openAssetFd(context, assetName)
        var handedOff = false
        return try {
            val length = afd.length
            check(length >= 0L) {
                "Asset $assetName has unknown length ($length); must be stored uncompressed"
            }
            val fingerprint = fdSliceFingerprint(afd.fileDescriptor, afd.startOffset, length)
            openMappableProxyFd(
                context = context,
                cacheSubdir = cacheSubdir,
                cacheScope = sha256Hex(assetName),
                versionFingerprint = fingerprint,
                cacheKey = assetName,
                size = length,
                requireSharedMapping = requireSharedMapping,
                openCallback = {
                    handedOff = true
                    AssetSliceCallback(afd)
                },
                extractTo = { temp ->
                    openAssetFd(context, assetName).use { srcAfd ->
                        val srcOffset = srcAfd.startOffset
                        srcAfd.createInputStream().use { input ->
                            FileOutputStream(temp).use { output ->
                                copyChannelSlice(
                                    src = input.channel,
                                    startOffset = srcOffset,
                                    length = length,
                                    dst = output.channel,
                                    label = assetName,
                                )
                            }
                        }
                    }
                },
            )
        } finally {
            if (!handedOff) runQuietly { afd.close() }
        }
    }

    /**
     * Opens a read-only offset-0 mappable FD backed by AppFuse when available, falling back to a
     * persistent version-fingerprinted file under
     * `<cacheDir>/<cacheSubdir>/<cacheScope>/<versionFingerprint>/` when AppFuse is unavailable
     * or rejects the required mapping mode.
     */
    @Throws(ErrnoException::class)
    fun openMappableProxyFd(
        context: Context,
        cacheSubdir: String,
        cacheScope: String,
        versionFingerprint: String,
        cacheKey: String,
        size: Long,
        requireSharedMapping: Boolean,
        openCallback: () -> ProxyFileDescriptorCallback,
        extractTo: (File) -> Long,
    ): ParcelFileDescriptor {
        validateSegment(cacheSubdir, "cacheSubdir")
        validateSegment(cacheScope, "cacheScope")
        validateSegment(versionFingerprint, "versionFingerprint")
        require(cacheKey.isNotEmpty()) { "cacheKey must not be empty" }
        require(size >= 0L) { "size must be non-negative: $size" }

        val cacheRoot = File(File(context.cacheDir, cacheSubdir), cacheScope)
        var proxy: ParcelFileDescriptor? = null
        return try {
            proxy = openProxy(context, cacheKey, openCallback)
            probeMapping(proxy, requireSharedMapping)
            reclaimStaging(cacheRoot)
            proxy
        } catch (error: ErrnoException) {
            proxy?.let { runQuietly { it.close() } }
            fallback(
                cacheSubdir = cacheSubdir,
                cacheRoot = cacheRoot,
                versionFingerprint = versionFingerprint,
                cacheKey = cacheKey,
                size = size,
                extractTo = extractTo,
                cause = error,
            )
        }
    }

    /** Computes a deterministic version fingerprint for a sliced host file descriptor. */
    @Throws(ErrnoException::class)
    fun fdSliceFingerprint(fd: FileDescriptor, startOffset: Long, length: Long): String {
        val stat = Os.fstat(fd)
        val raw = "${stat.st_dev}:${stat.st_ino}:${stat.st_size}:" +
            "${stat.st_mtim.tv_sec}:${stat.st_mtim.tv_nsec}:$startOffset:$length"
        return sha256Hex(raw)
    }

    internal fun stageFile(
        cacheRoot: File,
        versionFingerprint: String,
        cacheKey: String,
        size: Long,
        writeTemp: (File) -> Long,
    ): File {
        validateSegment(versionFingerprint, "versionFingerprint")
        require(cacheKey.isNotEmpty()) { "cacheKey must not be empty" }
        require(size >= 0L) { "size must be non-negative: $size" }

        val directory = File(cacheRoot, versionFingerprint)
        if (!directory.mkdirs() && !directory.isDirectory) {
            throw IOException("Failed creating staging directory $directory")
        }
        val target = File(directory, "${sha256Hex(cacheKey)}.asset")
        if (!target.isFile || target.length() != size) {
            // Unique per-writer temp file + atomic rename prevents cross-process staging races.
            val temp = File.createTempFile(".staging-", ".tmp", directory)
            var moved = false
            try {
                val written = writeTemp(temp)
                if (written != size) {
                    throw IOException("Staged $cacheKey wrote $written bytes, expected $size")
                }
                Files.move(
                    temp.toPath(),
                    target.toPath(),
                    StandardCopyOption.ATOMIC_MOVE,
                    StandardCopyOption.REPLACE_EXISTING,
                )
                moved = true
            } finally {
                if (!moved) temp.delete()
            }
        }
        pruneStaleChildren(cacheRoot, keepName = versionFingerprint)
        return target
    }

    internal fun reclaimStaging(cacheRoot: File) {
        if (cacheRoot.exists()) {
            cacheRoot.deleteRecursively()
        }
    }

    internal fun pruneStaleChildren(rootDir: File, keepName: String) {
        val entries = rootDir.listFiles() ?: return
        for (entry in entries) {
            if (entry.name != keepName) {
                entry.deleteRecursively()
            }
        }
    }

    internal fun validateSegment(value: String, field: String) {
        require(
            value.isNotEmpty() &&
                value != "." &&
                value != ".." &&
                '/' !in value &&
                '\u0000' !in value,
        ) {
            "Invalid $field: $value"
        }
    }

    internal fun sha256Hex(value: String): String = MessageDigest.getInstance("SHA-256")
        .digest(value.toByteArray(Charsets.UTF_8))
        .toHexString(0, FINGERPRINT_HEX_LEN / 2)

    private fun openProxy(
        context: Context,
        label: String,
        openCallback: () -> ProxyFileDescriptorCallback,
    ): ParcelFileDescriptor {
        val callback = openCallback()
        return try {
            val storage = context.getSystemService(StorageManager::class.java)
                ?: throw FileNotFoundException("StorageManager 不可用")
            storage.openProxyFileDescriptor(
                ParcelFileDescriptor.MODE_READ_ONLY,
                callback,
                QueuedWork.handler,
            )
        } catch (error: IOException) {
            callback.onRelease()
            // StorageManager reports an unavailable AppFuse bridge as a plain IOException.
            val errno = when (val cause = error.cause) {
                is ErrnoException -> cause.errno
                is RemoteException -> OsConstants.EIO
                else -> OsConstants.ENODEV
            }
            throw ErrnoException("openProxyFileDescriptor $label", errno, error)
        } catch (error: RuntimeException) {
            callback.onRelease()
            throw when (error) {
                is SecurityException -> ErrnoException(
                    "openProxyFileDescriptor $label",
                    OsConstants.EACCES,
                    error,
                )

                is UnsupportedOperationException -> ErrnoException(
                    "openProxyFileDescriptor $label",
                    OsConstants.EOPNOTSUPP,
                    error,
                )

                else -> error
            }
        }
    }

    // One read-only page tests mapping policy without faulting any payload bytes in.
    private fun probeMapping(file: ParcelFileDescriptor, requireSharedMapping: Boolean) {
        val page = Os.sysconf(OsConstants._SC_PAGESIZE)
        val flags = if (requireSharedMapping) OsConstants.MAP_SHARED else OsConstants.MAP_PRIVATE
        Os.munmap(
            Os.mmap(0, page, OsConstants.PROT_READ, flags, file.fileDescriptor, 0),
            page,
        )
    }

    private fun fallback(
        cacheSubdir: String,
        cacheRoot: File,
        versionFingerprint: String,
        cacheKey: String,
        size: Long,
        extractTo: (File) -> Long,
        cause: ErrnoException,
    ): ParcelFileDescriptor {
        if (cause.errno !in APPFUSE_UNAVAILABLE) throw cause
        val descriptor = try {
            val target = stageFile(cacheRoot, versionFingerprint, cacheKey, size, extractTo)
            ParcelFileDescriptor.open(target, ParcelFileDescriptor.MODE_READ_ONLY)
        } catch (error: ErrnoException) {
            throw error
        } catch (error: IOException) {
            val errno = (error.cause as? ErrnoException)?.errno ?: OsConstants.EIO
            throw ErrnoException("stage $cacheKey", errno, error)
        }
        if (reportedFallbacks.add(cacheSubdir)) {
            Log.i(
                TAG,
                "AppFuse 不可用或拒绝映射，改用 cache 缓存副本: $cacheSubdir/$cacheKey " +
                    "(errno=${cause.errno})",
            )
        }
        return descriptor
    }

    private fun copyChannelSlice(
        src: FileChannel,
        startOffset: Long,
        length: Long,
        dst: FileChannel,
        label: String,
    ): Long {
        var copied = 0L
        while (copied < length) {
            val n = src.transferTo(startOffset + copied, length - copied, dst)
            if (n <= 0L) {
                throw IOException("Short transfer for $label at $copied/$length")
            }
            copied += n
        }
        return copied
    }

    private class AssetSliceCallback(private val afd: AssetFileDescriptor) :
        ProxyFileDescriptorCallback() {
        private val startOffset = afd.startOffset
        private val length = afd.length

        override fun onGetSize(): Long = length

        override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
            if (offset < 0L) throw ErrnoException("pread asset", OsConstants.EINVAL)
            if (size <= 0 || offset >= length) return 0
            val toRead = minOf(size.toLong(), length - offset).toInt()
            var total = 0
            while (total < toRead) {
                val n = try {
                    Os.pread(
                        afd.fileDescriptor,
                        data,
                        total,
                        toRead - total,
                        startOffset + offset + total,
                    )
                } catch (error: ErrnoException) {
                    if (error.errno == OsConstants.EINTR) continue
                    throw error
                }
                if (n <= 0) break
                total += n
            }
            return total
        }

        override fun onRelease() {
            runQuietly { afd.close() }
        }
    }
}
