package com.github.rosetta.core

import android.content.Context
import android.content.res.AssetFileDescriptor
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.core.parcel.AssetFileResult
import java.io.File
import java.io.FileNotFoundException
import java.io.FileOutputStream
import java.io.IOException
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Each canonical name keeps one AppFuse inode or staged file for the lifetime of :supervisor. */
internal object SupervisorAssetFiles {
    private val files = mutableMapOf<String, ParcelFileDescriptor>()
    private val mutex = Mutex()
    private var reportedFallback = false

    /** Drops copies a killed :supervisor left between opening and unlinking them. */
    fun clearStaging(context: Context) {
        File(context.cacheDir, STAGING).deleteRecursively()
    }

    suspend fun open(context: Context, name: String): AssetFileResult {
        require(
            '\u0000' !in name && name.split('/').all {
                it.isNotEmpty() && it != "." && it != ".."
            },
        ) {
            "Invalid resource path: $name"
        }
        return try {
            val original = mutex.withLock { files.getOrPut(name) { create(context, name) } }
            // AIDL writes its return PFD with PARCELABLE_WRITE_RETURN_VALUE, closing that object.
            AssetFileResult(original.dup(), 0)
        } catch (error: ErrnoException) {
            AssetFileResult(null, error.errno)
        } catch (error: IOException) {
            AssetFileResult(null, (error.cause as? ErrnoException)?.errno ?: OsConstants.EIO)
        }
    }

    private fun create(context: Context, name: String): ParcelFileDescriptor {
        val proxy = try {
            openProxy(context, name)
        } catch (error: ErrnoException) {
            return fallback(context, name, error)
        }
        return try {
            probeSharedMapping(proxy)
            proxy
        } catch (error: ErrnoException) {
            proxy.close()
            fallback(context, name, error)
        }
    }

    // AppFuse can be missing or refuse shared mappings under the current policy.
    // The asset then becomes an ordinary unlinked file under cache, which every
    // worker can map; any other failure stays an error.
    private fun fallback(
        context: Context,
        name: String,
        cause: ErrnoException,
    ): ParcelFileDescriptor {
        if (cause.errno !in APPFUSE_UNAVAILABLE) throw cause
        val staged = stage(context, name)
        if (!reportedFallback) {
            reportedFallback = true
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

    // A regular file on the data partition is mappable by every worker. The name
    // is unlinked right after the open, so the inode lives on the FD alone.
    private fun stage(context: Context, name: String): ParcelFileDescriptor {
        val directory = File(context.cacheDir, STAGING)
        if (!directory.isDirectory && !directory.mkdirs()) {
            throw ErrnoException("mkdirs $directory", OsConstants.EIO)
        }
        val path = File.createTempFile("asset", ".tmp", directory)
        try {
            context.assets.open("$ROOT/$name").use { input ->
                FileOutputStream(path).use { output -> input.copyTo(output) }
            }
            val file = ParcelFileDescriptor.open(path, ParcelFileDescriptor.MODE_READ_ONLY)
            if (!path.delete()) Log.w(TAG, "资源副本 unlink 失败，下次启动清理: $path")
            return file
        } catch (error: IOException) {
            path.delete()
            throw error
        }
    }

    private fun openProxy(context: Context, name: String): ParcelFileDescriptor {
        val asset = try {
            context.assets.openFd("$ROOT/$name")
        } catch (error: FileNotFoundException) {
            throw ErrnoException("openFd $name", OsConstants.ENOENT, error)
        }
        try {
            return IOUtils.openReadOnlyProxyFd(context, AssetCallback(asset))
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

    private const val TAG = "SupervisorAssetFiles"
    private const val ROOT = "uncompressed"
    private const val STAGING = "asset-fd"

    // These errnos mean AppFuse lacks the permission or capability, not that the
    // resource is unreadable; anything else stays an error.
    private val APPFUSE_UNAVAILABLE = setOf(
        OsConstants.EACCES,
        OsConstants.EPERM,
        OsConstants.ENODEV,
        OsConstants.EOPNOTSUPP,
        OsConstants.ENOSYS,
    )
}
