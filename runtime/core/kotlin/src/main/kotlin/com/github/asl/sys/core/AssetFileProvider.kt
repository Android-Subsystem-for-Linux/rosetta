package com.github.asl.sys.core

import android.content.ContentResolver
import android.content.Context
import android.net.Uri
import android.os.Binder
import android.os.ParcelFileDescriptor
import android.os.Process
import android.system.ErrnoException
import android.system.OsConstants
import com.github.asl.foundation.io.ProxyAssetFds
import com.github.asl.foundation.os.AppGlobals
import com.github.asl.foundation.os.BaseContentProvider
import java.io.FileNotFoundException
import java.io.IOException

/**
 * Serves uncompressed `ZIP_STORED` APK assets from `:boss` as shared offset-0 mappable FDs
 * (via [ProxyAssetFds.Pool] + [ProxyAssetFds.openAssetSliceFd]) so every Sentry/executor shares
 * one kernel inode and page cache while keeping `framework/process` purely about scheduling.
 */
class AssetFileProvider : BaseContentProvider("仅支持只读打开资产文件") {
    private val pool = ProxyAssetFds.Pool()

    private val hostContext: Context
        get() = requireNotNull(context).applicationContext

    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        require(mode == "r") { "仅支持只读模式: $mode" }
        val caller = Binder.getCallingUid()
        if (caller != Process.myUid()) {
            throw SecurityException("仅允许同 UID 进程访问资产: $caller")
        }
        val name = uri.path?.removePrefix("/").orEmpty()
        ProxyAssetFds.validateAssetName(name)
        return try {
            // ContentProvider writes its return PFD with PARCELABLE_WRITE_RETURN_VALUE, closing it.
            pool.dup(name) {
                ProxyAssetFds.openAssetSliceFd(
                    context = hostContext,
                    assetName = name,
                    cacheSubdir = STAGING,
                    requireSharedMapping = true,
                )
            }
        } catch (error: FileNotFoundException) {
            throw error
        } catch (error: ErrnoException) {
            if (error.errno == OsConstants.ENOENT) {
                throw FileNotFoundException("Asset not found: $name").apply { initCause(error) }
            }
            throw IllegalStateException("open $name failed (errno=${error.errno})", error)
        } catch (error: IOException) {
            val errno = (error.cause as? ErrnoException)?.errno ?: OsConstants.EIO
            throw IllegalStateException("open $name failed (errno=$errno)", error)
        }
    }

    override fun shutdown() {
        pool.close()
        super.shutdown()
    }

    companion object {
        private const val STAGING = "asset-fd"

        val authority: String
            get() = "${AppGlobals.application.packageName}.assets"

        fun uri(name: String): Uri {
            ProxyAssetFds.validateAssetName(name)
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
    }
}
