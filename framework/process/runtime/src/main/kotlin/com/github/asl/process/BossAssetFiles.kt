package com.github.asl.process

import android.content.Context
import android.content.res.AssetFileDescriptor
import android.os.FileUtils
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.asl.foundation.openProxyFd
import com.github.asl.parcel.process.AssetFileResult
import java.io.Closeable
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Deferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async

/** One FD per canonical asset name, kept for the lifetime of :boss. */
internal class BossAssetFiles(private val context: Context, private val scope: CoroutineScope) :
    Closeable {
    private val opened = ConcurrentHashMap<String, Deferred<ParcelFileDescriptor>>()
    private val reportedFallback = AtomicBoolean()
    private val closed = AtomicBoolean()

    suspend fun open(name: String): AssetFileResult {
        require(
            '\u0000' !in name && name.split('/').all {
                it.isNotEmpty() && it != "." && it != ".."
            },
        ) {
            "Invalid resource path: $name"
        }
        return try {
            // AIDL writes its return PFD with PARCELABLE_WRITE_RETURN_VALUE, closing that object.
            AssetFileResult(share(name).dup(), 0)
        } catch (error: ErrnoException) {
            AssetFileResult(null, error.errno)
        } catch (error: IOException) {
            AssetFileResult(null, (error.cause as? ErrnoException)?.errno ?: OsConstants.EIO)
        }
    }

    // One creator per name, on the instance scope so a cancelled caller cannot
    // abort another request; different names never wait for each other.
    @OptIn(ExperimentalCoroutinesApi::class)
    private suspend fun share(name: String): ParcelFileDescriptor {
        if (closed.get()) throw ErrnoException("open $name", OsConstants.ECANCELED)
        val file = opened.computeIfAbsent(name) {
            scope.async { create(name) }.also { deferred ->
                deferred.invokeOnCompletion {
                    if (closed.get() && !deferred.isCancelled) {
                        runCatching { deferred.getCompleted().close() }.onFailure {}
                    }
                }
            }
        }
        if (closed.get()) {
            opened.remove(name, file)
            file.cancel()
            throw ErrnoException("open $name", OsConstants.ECANCELED)
        }
        return try {
            file.await()
        } catch (error: CancellationException) {
            throw error
        } catch (error: Exception) {
            // A failed create is not worth caching; the next request retries.
            opened.remove(name, file)
            throw error
        }
    }

    @OptIn(ExperimentalCoroutinesApi::class)
    override fun close() {
        if (!closed.compareAndSet(false, true)) return
        val entries = opened.values.toList()
        opened.clear()
        for (deferred in entries) {
            if (deferred.isCompleted && !deferred.isCancelled) {
                runCatching { deferred.getCompleted().close() }.onFailure {}
            } else {
                deferred.cancel()
            }
        }
    }

    private fun create(name: String): ParcelFileDescriptor {
        val proxy = try {
            openProxy(name)
        } catch (error: ErrnoException) {
            return fallback(name, error)
        }
        return try {
            probeSharedMapping(proxy)
            proxy
        } catch (error: ErrnoException) {
            proxy.close()
            fallback(name, error)
        }
    }

    // AppFuse can be missing or refuse shared mappings under the current policy.
    // The asset then becomes an ordinary unlinked file under cache, which every
    // employee can map; any other failure stays an error.
    private fun fallback(name: String, cause: ErrnoException): ParcelFileDescriptor {
        if (cause.errno !in APPFUSE_UNAVAILABLE) throw cause
        val staged = stage(name)
        if (reportedFallback.compareAndSet(false, true)) {
            Log.i(TAG, "AppFuse 不可用或不能共享映射，改用 cache 副本: $name: ${cause.errno}")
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

    // A regular file on the data partition is mappable by every employee. The name
    // is unlinked right after the open, so the inode lives on the FD alone.
    private fun stage(name: String): ParcelFileDescriptor {
        val directory = File(context.cacheDir, STAGING)
        if (!directory.isDirectory && !directory.mkdirs()) {
            throw ErrnoException("mkdirs $directory", OsConstants.EIO)
        }
        val path = File.createTempFile("asset", ".tmp", directory)
        try {
            context.assets.open(name).use { input ->
                FileOutputStream(path).use { output -> FileUtils.copy(input, output) }
            }
            val file = ParcelFileDescriptor.open(path, ParcelFileDescriptor.MODE_READ_ONLY)
            if (!path.delete()) Log.w(TAG, "资源副本 unlink 失败，下次启动清理: $path")
            return file
        } catch (error: IOException) {
            path.delete()
            throw error
        }
    }

    private fun openProxy(name: String): ParcelFileDescriptor {
        val asset = try {
            context.assets.openFd(name)
        } catch (error: FileNotFoundException) {
            throw ErrnoException("openFd $name", OsConstants.ENOENT, error)
        }
        try {
            return openProxyFd(
                context,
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
        private const val TAG = "BossAssetFiles"
        private const val STAGING = "asset-fd"

        // Only a killed predecessor leaves a copy behind; every live one is unlinked right after open.
        fun cleanStaging(context: Context) {
            File(context.cacheDir, STAGING).deleteRecursively()
        }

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
