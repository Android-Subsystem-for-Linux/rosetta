package com.github.asl.sys.core

import android.content.ContentResolver
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.AssetFileDescriptor
import android.net.Uri
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.core.util.AtomicFile
import com.github.asl.foundation.io.SeekableZstdReader
import com.github.asl.foundation.io.openProxyFd
import com.github.asl.foundation.os.BaseContentProvider
import com.github.asl.foundation.split.ApkServiceLoader
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.security.MessageDigest
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Serves seekable-zstd-compressed APK assets (`<name>.zst`) as shared offset-0 mappable FDs of the
 * decompressed image (AppFuse proxy first, persistent APK-fingerprinted decompressed cache fallback
 * via [AtomicFile]) from `:boss` so every Sentry/executor shares one kernel inode and page cache
 * while keeping `framework/process` purely about scheduling.
 */
class AssetFileProvider : BaseContentProvider("仅支持只读打开资产文件") {
    private val opened = ConcurrentHashMap<String, CompletableFuture<ParcelFileDescriptor>>()
    private val reportedFallback = AtomicBoolean()
    private val closed = AtomicBoolean()
    private val refreshLock = Any()
    private lateinit var appContext: Context

    @Volatile
    private lateinit var assetContext: Context

    @Volatile
    private var splitFingerprint: String = ""

    override fun onCreate(): Boolean {
        appContext = requireNotNull(context).applicationContext
        assetContext = appContext
        splitFingerprint = ApkServiceLoader.splitFingerprint(appContext)
        return true
    }

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        require(mode == "r") { "仅支持只读模式: $mode" }
        val caller = Binder.getCallingUid()
        if (caller != Process.myUid()) {
            throw SecurityException("仅允许同 UID 进程访问资产: $caller")
        }
        val name = uri.path?.removePrefix("/").orEmpty()
        validateAssetName(name)
        return try {
            // ContentProvider writes its return PFD with PARCELABLE_WRITE_RETURN_VALUE, closing it.
            share(name).dup()
        } catch (error: ErrnoException) {
            if (error.errno == OsConstants.ENOENT) {
                throw FileNotFoundException("Asset not found: $name").apply { initCause(error) }
            }
            throw IllegalStateException("open $name failed (errno=${error.errno})", error)
        } catch (error: IOException) {
            if (error is FileNotFoundException) throw error
            val errno = (error.cause as? ErrnoException)?.errno ?: OsConstants.EIO
            throw IllegalStateException("open $name failed (errno=$errno)", error)
        }
    }

    override fun shutdown() {
        if (!closed.compareAndSet(false, true)) return
        val entries = opened.values.toList()
        opened.clear()
        for (entry in entries) {
            entry.thenAccept { file -> runCatching { file.close() }.onFailure {} }
        }
        super.shutdown()
    }

    // Single-flight creator per name; failed creates are evicted so later requests can retry.
    // Must complete pending future and evict on any failure so concurrent waiters never hang.
    @Suppress("TooGenericExceptionCaught")
    private fun share(name: String): ParcelFileDescriptor {
        if (closed.get()) throw ErrnoException("open $name", OsConstants.ECANCELED)
        opened[name]?.let { return awaitEntry(name, it) }
        val pending = CompletableFuture<ParcelFileDescriptor>()
        val existing = opened.putIfAbsent(name, pending)
        if (existing != null) return awaitEntry(name, existing)
        if (closed.get()) {
            opened.remove(name, pending)
            val error = ErrnoException("open $name", OsConstants.ECANCELED)
            pending.completeExceptionally(error)
            throw error
        }
        return try {
            val created = create(name)
            if (closed.get()) {
                runCatching { created.close() }.onFailure {}
                opened.remove(name, pending)
                val error = ErrnoException("open $name", OsConstants.ECANCELED)
                pending.completeExceptionally(error)
                throw error
            }
            pending.complete(created)
            created
        } catch (error: Throwable) {
            opened.remove(name, pending)
            pending.completeExceptionally(error)
            throw error
        }
    }

    // Unwraps CompletableFuture's ExecutionException directly to its original cause.
    @Suppress("SwallowedException")
    private fun awaitEntry(
        name: String,
        future: CompletableFuture<ParcelFileDescriptor>,
    ): ParcelFileDescriptor = try {
        future.get()
    } catch (error: ExecutionException) {
        when (val cause = error.cause) {
            is ErrnoException -> throw cause
            is IOException -> throw cause
            is RuntimeException -> throw cause
            is Error -> throw cause
            else -> throw IllegalStateException("open $name failed", cause ?: error)
        }
    } catch (error: InterruptedException) {
        Thread.currentThread().interrupt()
        throw ErrnoException("open $name", OsConstants.EINTR, error)
    }

    private fun create(name: String): ParcelFileDescriptor {
        val proxy = try {
            openProxy(name)
        } catch (error: ErrnoException) {
            return fallback(name, error)
        }
        return try {
            probeSharedMapping(proxy)
            reclaimStaging()
            proxy
        } catch (error: ErrnoException) {
            proxy.close()
            fallback(name, error)
        }
    }

    // AppFuse can be missing or refuse shared mappings under the current policy.
    // The asset then lives as a persistent APK-fingerprinted file under cache so restarts
    // reuse it without recopying; any other failure stays an error.
    private fun fallback(name: String, cause: ErrnoException): ParcelFileDescriptor {
        if (cause.errno !in APPFUSE_UNAVAILABLE) throw cause
        val staged = stage(name)
        if (reportedFallback.compareAndSet(false, true)) {
            Log.i(TAG, "AppFuse 不可用或不能共享映射，改用 cache 缓存副本: $name: ${cause.errno}")
        }
        return staged
    }

    // The mapping permission belongs to the AppFuse mount and this app's security
    // domain. One read-only shared page tests it without faulting any data in.
    private fun probeSharedMapping(file: ParcelFileDescriptor) {
        val page = Os.sysconf(OsConstants._SC_PAGESIZE)
        Os.munmap(
            Os.mmap(0, page, OsConstants.PROT_READ, OsConstants.MAP_SHARED, file.fileDescriptor, 0),
            page,
        )
    }

    private fun stage(name: String): ParcelFileDescriptor {
        val (ctx, reader) = openSeekableReader(name)
        reader.use { zstd ->
            val expectedLength = zstd.uncompressedSize
            val root = File(appContext.cacheDir, STAGING)
            val apkTag = apkFingerprint(ctx)
            val directory = File(root, apkTag)
            if (!directory.mkdirs() && !directory.isDirectory) {
                throw ErrnoException("mkdirs $directory", OsConstants.EIO)
            }
            val target = File(directory, "${sha256Hex(name)}.asset")
            if (!target.isFile || target.length() != expectedLength) {
                val atomic = AtomicFile(target)
                val output = atomic.startWrite()
                var finished = false
                try {
                    val written = ParcelFileDescriptor.dup(output.fd).use { dst ->
                        zstd.decompressTo(dst)
                    }
                    if (written != expectedLength) {
                        throw ErrnoException(
                            "decompress $name wrote $written bytes, expected $expectedLength",
                            OsConstants.EIO,
                        )
                    }
                    atomic.finishWrite(output)
                    finished = true
                } catch (error: SeekableZstdReader.IoException) {
                    throw ErrnoException("decompress $name", error.errno, error)
                } finally {
                    if (!finished) atomic.failWrite(output)
                }
            }
            pruneStaleStaging(root, keep = apkTag)
            return ParcelFileDescriptor.open(target, ParcelFileDescriptor.MODE_READ_ONLY)
        }
    }

    private fun apkFingerprint(ctx: Context): String {
        val appInfo = ctx.applicationInfo
        val apkPaths = buildList {
            appInfo.sourceDir?.let(::add)
            appInfo.splitSourceDirs?.forEach(::add)
        }.sorted()
        check(apkPaths.isNotEmpty()) { "ApplicationInfo has no APK sourceDir" }
        val digest = MessageDigest.getInstance("SHA-256")
        for (apkPath in apkPaths) {
            val stat = Os.stat(apkPath)
            val entry = "$apkPath\u0000${stat.st_dev}:${stat.st_ino}:${stat.st_size}:" +
                "${stat.st_mtim.tv_sec}:${stat.st_mtim.tv_nsec}\u0000"
            digest.update(entry.toByteArray(Charsets.UTF_8))
        }
        return digest.digest().toHexString(0, FINGERPRINT_HEX_LEN / 2)
    }

    private fun reclaimStaging() {
        val root = File(appContext.cacheDir, STAGING)
        if (root.exists()) {
            root.deleteRecursively()
        }
    }

    private fun pruneStaleStaging(root: File, keep: String) {
        val entries = root.listFiles() ?: return
        for (entry in entries) {
            if (entry.name != keep) {
                entry.deleteRecursively()
            }
        }
    }

    private fun openProxy(name: String): ParcelFileDescriptor {
        val (ctx, reader) = openSeekableReader(name)
        try {
            return openProxyFd(
                ctx,
                ParcelFileDescriptor.MODE_READ_ONLY,
                AssetCallback(reader),
            )
        } catch (error: IOException) {
            reader.close()
            // StorageManager reports an unavailable AppFuse bridge as a plain IOException.
            val errno = when (val cause = error.cause) {
                is ErrnoException -> cause.errno
                is RemoteException -> OsConstants.EIO
                else -> OsConstants.ENODEV
            }
            throw ErrnoException("openProxyFileDescriptor $name", errno, error)
        } catch (error: RuntimeException) {
            reader.close()
            throw when (error) {
                is SecurityException -> ErrnoException(
                    "openProxyFileDescriptor $name",
                    OsConstants.EACCES,
                    error,
                )

                is UnsupportedOperationException -> ErrnoException(
                    "openProxyFileDescriptor $name",
                    OsConstants.EOPNOTSUPP,
                    error,
                )

                else -> error
            }
        }
    }

    private fun openSeekableReader(name: String): Pair<Context, SeekableZstdReader> {
        val archiveName = archiveAssetName(name)
        val (ctx, asset) = try {
            openAssetFd(archiveName)
        } catch (error: FileNotFoundException) {
            throw ErrnoException("openFd $archiveName", OsConstants.ENOENT, error)
        }
        val reader = asset.use { afd ->
            try {
                SeekableZstdReader.open(afd.parcelFileDescriptor, afd.startOffset, afd.length)
            } catch (error: SeekableZstdReader.IoException) {
                throw ErrnoException("open seekable $archiveName", error.errno, error)
            }
        }
        return ctx to reader
    }

    private fun openAssetFd(name: String): Pair<Context, AssetFileDescriptor> {
        val current = assetContext
        return try {
            current to current.assets.openFd(name)
        } catch (error: FileNotFoundException) {
            val refreshed = refreshAssetContext() ?: throw error
            refreshed to refreshed.assets.openFd(name)
        }
    }

    private fun refreshAssetContext(): Context? {
        val live = ApkServiceLoader.splitFingerprint(appContext)
        if (live == splitFingerprint) return null
        return synchronized(refreshLock) {
            if (live == splitFingerprint) {
                assetContext
            } else {
                val refreshed = try {
                    appContext.createPackageContext(appContext.packageName, 0)
                } catch (error: PackageManager.NameNotFoundException) {
                    Log.w(
                        TAG,
                        "Refreshing assetContext failed for ${appContext.packageName}",
                        error,
                    )
                    return@synchronized null
                }
                assetContext = refreshed
                splitFingerprint = live
                refreshed
            }
        }
    }

    private class AssetCallback(private val reader: SeekableZstdReader) :
        ProxyFileDescriptorCallback() {
        override fun onGetSize(): Long = reader.uncompressedSize

        override fun onRead(offset: Long, size: Int, data: ByteArray): Int = try {
            reader.readAt(offset, data, size)
        } catch (error: SeekableZstdReader.IoException) {
            throw ErrnoException(
                "pread seekable asset offset=$offset size=$size",
                error.errno,
                error,
            )
        }

        override fun onRelease() {
            reader.close()
        }
    }

    companion object {
        private const val TAG = "AssetFileProvider"
        private const val STAGING = "asset-fd"
        private const val ARCHIVE_SUFFIX = ".zst"
        private const val FINGERPRINT_HEX_LEN = 32

        private fun archiveAssetName(name: String): String = "$name$ARCHIVE_SUFFIX"

        fun authority(context: Context): String = "${context.packageName}.assets"

        fun uri(context: Context, name: String): Uri {
            validateAssetName(name)
            return Uri.Builder()
                .scheme(ContentResolver.SCHEME_CONTENT)
                .authority(authority(context))
                .apply { name.split('/').forEach(::appendPath) }
                .build()
        }

        fun open(context: Context, name: String): ParcelFileDescriptor {
            val appContext = context.applicationContext
            val authority = authority(appContext)
            val target = uri(appContext, name)
            val client = appContext.contentResolver.acquireUnstableContentProviderClient(authority)
                ?: throw IllegalStateException("AssetFileProvider unavailable: $authority")
            return client.use { provider ->
                checkNotNull(provider.openFile(target, "r")) {
                    "AssetFileProvider returned null FD for $name"
                }
            }
        }

        internal fun validateAssetName(name: String) {
            require(
                '\u0000' !in name && name.split('/').all {
                    it.isNotEmpty() && it != "." && it != ".."
                },
            ) {
                "Invalid resource path: $name"
            }
        }

        private fun sha256Hex(value: String): String = MessageDigest.getInstance("SHA-256")
            .digest(value.toByteArray(Charsets.UTF_8))
            .toHexString(0, FINGERPRINT_HEX_LEN / 2)

        // These errnos mean AppFuse lacks the permission or capability, not that
        // the resource is unreadable; anything else stays an error.
        private val APPFUSE_UNAVAILABLE = setOf(
            OsConstants.EACCES,
            OsConstants.EPERM,
            OsConstants.ENODEV,
            OsConstants.EOPNOTSUPP,
            OsConstants.ENOSYS,
        )
    }
}
