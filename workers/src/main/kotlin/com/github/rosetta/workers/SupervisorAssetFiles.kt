package com.github.rosetta.workers

import android.content.Context
import android.content.res.AssetFileDescriptor
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.os.storage.StorageManager
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.rosetta.workers.parcel.AssetFileResult
import java.io.FileNotFoundException
import java.io.IOException
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Each canonical name keeps one AppFuse inode for the lifetime of :supervisor. */
internal object SupervisorAssetFiles {
    private val files = mutableMapOf<String, ParcelFileDescriptor>()
    private val mutex = Mutex()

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
        val storage = context.getSystemService(StorageManager::class.java)
            ?: throw ErrnoException("StorageManager", OsConstants.ENODEV)
        val asset = try {
            context.assets.openFd("uncompressed/$name")
        } catch (error: FileNotFoundException) {
            throw ErrnoException("openFd $name", OsConstants.ENOENT, error)
        }
        try {
            return ProxyFileDescriptors.openReadOnly(storage, AssetCallback(asset))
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
                Log.w("SupervisorAssetFiles", "Closing asset descriptor", error)
            }
        }
    }
}
