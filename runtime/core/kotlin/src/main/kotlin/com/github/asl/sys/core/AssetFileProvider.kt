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
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.asl.foundation.io.ProxyAssetFds
import com.github.asl.foundation.os.AppGlobals
import com.github.asl.foundation.os.BaseContentProvider
import com.github.asl.foundation.split.ApkServiceLoader
import java.io.FileDescriptor
import java.io.FileNotFoundException
import java.io.IOException
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Serves uncompressed `ZIP_STORED` APK assets as shared offset-0 mappable FDs (AppFuse `pread`
 * proxy first, persistent APK-fingerprinted cache copy fallback via [ProxyAssetFds]) from `:boss`
 * so every Sentry/executor shares one kernel inode and page cache while keeping
 * `framework/process` purely about scheduling.
 */
class AssetFileProvider : BaseContentProvider("仅支持只读打开资产文件") {
    private val opened = ConcurrentHashMap<String, CompletableFuture<ParcelFileDescriptor>>()
    private val reportedFallback = AtomicBoolean()
    private val closed = AtomicBoolean()
    private val refreshLock = Any()

    private val hostContext: Context
        get() = requireNotNull(context).applicationContext

    @Volatile
    private lateinit var assetContext: Context

    @Volatile
    private var splitFingerprint: String = ""

    override fun onCreate(): Boolean {
        assetContext = hostContext
        splitFingerprint = ApkServiceLoader.splitFingerprint()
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
        val (ctx, asset) = try {
            openAssetFd(name)
        } catch (error: FileNotFoundException) {
            throw ErrnoException("openFd $name", OsConstants.ENOENT, error)
        }
        return asset.use { afd ->
            val startOffset = afd.startOffset
            val length = afd.length
            check(length >= 0L) {
                "Asset $name has unknown length ($length); must be stored uncompressed"
            }
            val fingerprint = ProxyAssetFds.apkFingerprint(ctx)
            ProxyAssetFds.openMappableProxyFd(
                context = hostContext,
                cacheSubdir = STAGING,
                versionFingerprint = fingerprint,
                cacheKey = name,
                size = length,
                requireSharedMapping = true,
                openCallback = { AssetSliceCallback(ctx.assets.openFd(name)) },
                extractTo = { dst ->
                    copyFdSlice(afd.fileDescriptor, startOffset, length, dst.fileDescriptor)
                },
                onFallback = { cause ->
                    if (reportedFallback.compareAndSet(false, true)) {
                        Log.i(
                            TAG,
                            "AppFuse 不可用或不能共享映射，改用 cache 缓存副本: $name: ${cause.errno}",
                        )
                    }
                },
            )
        }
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
        val live = ApkServiceLoader.splitFingerprint()
        if (live == splitFingerprint) return null
        return synchronized(refreshLock) {
            if (live == splitFingerprint) {
                assetContext
            } else {
                val base = hostContext
                val refreshed = try {
                    base.createPackageContext(base.packageName, 0)
                } catch (error: PackageManager.NameNotFoundException) {
                    Log.w(
                        TAG,
                        "Refreshing assetContext failed for ${base.packageName}",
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
            runCatching { afd.close() }.onFailure {}
        }
    }

    companion object {
        private const val TAG = "AssetFileProvider"
        private const val STAGING = "asset-fd"
        private const val COPY_BUFFER_BYTES = 256 * 1024

        val authority: String
            get() = "${AppGlobals.application.packageName}.assets"

        fun uri(name: String): Uri {
            validateAssetName(name)
            return Uri.Builder()
                .scheme(ContentResolver.SCHEME_CONTENT)
                .authority(authority)
                .apply { name.split('/').forEach(::appendPath) }
                .build()
        }

        fun open(name: String): ParcelFileDescriptor {
            val app = AppGlobals.application
            val targetAuthority = authority
            val target = uri(name)
            val client = app.contentResolver.acquireUnstableContentProviderClient(targetAuthority)
                ?: throw IllegalStateException("AssetFileProvider unavailable: $targetAuthority")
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

        private fun copyFdSlice(
            src: FileDescriptor,
            startOffset: Long,
            length: Long,
            dst: FileDescriptor,
        ): Long {
            val buf = ByteArray(COPY_BUFFER_BYTES)
            var copied = 0L
            while (copied < length) {
                val chunk = minOf(buf.size.toLong(), length - copied).toInt()
                val read = try {
                    Os.pread(src, buf, 0, chunk, startOffset + copied)
                } catch (error: ErrnoException) {
                    if (error.errno == OsConstants.EINTR) continue
                    throw error
                }
                if (read <= 0) {
                    throw ErrnoException("pread asset EOF at $copied/$length", OsConstants.EIO)
                }
                var written = 0
                while (written < read) {
                    val n = try {
                        Os.write(dst, buf, written, read - written)
                    } catch (error: ErrnoException) {
                        if (error.errno == OsConstants.EINTR) continue
                        throw error
                    }
                    if (n <= 0) {
                        throw ErrnoException("write staged asset short write", OsConstants.EIO)
                    }
                    written += n
                }
                copied += read.toLong()
            }
            return copied
        }
    }
}
