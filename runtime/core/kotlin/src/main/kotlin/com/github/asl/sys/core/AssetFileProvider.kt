package com.github.asl.sys.core

import android.content.ContentProvider
import android.content.ContentResolver
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.AssetFileDescriptor
import android.database.Cursor
import android.net.Uri
import android.os.Binder
import android.os.FileUtils
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import androidx.core.util.AtomicFile
import com.github.asl.foundation.ApkServiceLoader
import com.github.asl.foundation.io.openProxyFd
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.security.MessageDigest
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.atomic.AtomicBoolean

/**
 * Serves canonical APK assets as shared offset-0 mappable FDs (AppFuse proxy first, persistent
 * APK-fingerprinted cache fallback via [AtomicFile]) from `:boss` so every Sentry/executor shares
 * one kernel inode and page cache while keeping `framework/process` purely about scheduling.
 */
class AssetFileProvider : ContentProvider() {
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
        val name = uri.path?.removePrefix("/") ?: ""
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

    override fun query(
        uri: Uri,
        projection: Array<out String>?,
        selection: String?,
        selectionArgs: Array<out String>?,
        sortOrder: String?,
    ): Cursor = throw UnsupportedOperationException("仅支持只读打开资产文件")

    override fun getType(uri: Uri): String = throw UnsupportedOperationException("仅支持只读打开资产文件")

    override fun insert(uri: Uri, values: ContentValues?): Uri =
        throw UnsupportedOperationException("仅支持只读打开资产文件")

    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int =
        throw UnsupportedOperationException("仅支持只读打开资产文件")

    override fun update(
        uri: Uri,
        values: ContentValues?,
        selection: String?,
        selectionArgs: Array<out String>?,
    ): Int = throw UnsupportedOperationException("仅支持只读打开资产文件")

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
        val (ctx, expectedLength) = openAssetFd(name).let { (resolvedCtx, fd) ->
            resolvedCtx to fd.use { it.length }
        }
        val root = File(appContext.cacheDir, STAGING)
        val apkTag = apkFingerprint(ctx)
        val directory = File(root, apkTag)
        if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
            throw ErrnoException("mkdirs $directory", OsConstants.EIO)
        }
        val target = File(directory, "${sha256Hex(name)}.asset")
        if (!target.isFile || target.length() != expectedLength) {
            val atomic = AtomicFile(target)
            val output = atomic.startWrite()
            var finished = false
            try {
                openAssetStream(ctx, name).use { input -> FileUtils.copy(input, output) }
                atomic.finishWrite(output)
                finished = true
            } finally {
                if (!finished) atomic.failWrite(output)
            }
        }
        pruneStaleStaging(root, keep = apkTag)
        return ParcelFileDescriptor.open(target, ParcelFileDescriptor.MODE_READ_ONLY)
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
        val (ctx, asset) = try {
            openAssetFd(name)
        } catch (error: FileNotFoundException) {
            throw ErrnoException("openFd $name", OsConstants.ENOENT, error)
        }
        try {
            return openProxyFd(
                ctx,
                ParcelFileDescriptor.MODE_READ_ONLY,
                AssetCallback(asset),
            )
        } catch (error: IOException) {
            asset.close()
            // StorageManager reports an unavailable AppFuse bridge as a plain IOException.
            val errno = when (val cause = error.cause) {
                is ErrnoException -> cause.errno
                is RemoteException -> OsConstants.EIO
                else -> OsConstants.ENODEV
            }
            throw ErrnoException("openProxyFileDescriptor $name", errno, error)
        } catch (error: RuntimeException) {
            asset.close()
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

    private fun openAssetFd(name: String): Pair<Context, AssetFileDescriptor> {
        val current = assetContext
        return try {
            current to current.assets.openFd(name)
        } catch (error: FileNotFoundException) {
            val refreshed = refreshAssetContext() ?: throw error
            refreshed to refreshed.assets.openFd(name)
        }
    }

    private fun openAssetStream(ctx: Context, name: String): InputStream = try {
        ctx.assets.open(name)
    } catch (error: FileNotFoundException) {
        val refreshed = refreshAssetContext() ?: throw error
        refreshed.assets.open(name)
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

    private class AssetCallback(private val asset: AssetFileDescriptor) :
        ProxyFileDescriptorCallback() {
        override fun onGetSize() = asset.length

        override fun onRead(offset: Long, size: Int, data: ByteArray): Int {
            val count = minOf(size.toLong(), (asset.length - offset).coerceAtLeast(0)).toInt()
            var done = 0
            while (done < count) {
                val n = Os.pread(
                    asset.fileDescriptor,
                    data,
                    done,
                    count - done,
                    asset.startOffset + offset + done,
                )
                if (n == 0) throw ErrnoException("pread asset", OsConstants.EIO)
                done += n
            }
            return done
        }

        override fun onRelease() {
            try {
                asset.close()
            } catch (error: IOException) {
                Log.w(TAG, "Closing asset descriptor", error)
            }
        }
    }

    companion object {
        private const val TAG = "AssetFileProvider"
        private const val STAGING = "asset-fd"
        private const val FINGERPRINT_HEX_LEN = 32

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
