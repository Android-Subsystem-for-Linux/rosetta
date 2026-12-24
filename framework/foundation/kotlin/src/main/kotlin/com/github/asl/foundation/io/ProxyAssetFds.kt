package com.github.asl.foundation.io

import android.content.Context
import android.os.ParcelFileDescriptor
import android.os.ProxyFileDescriptorCallback
import android.os.RemoteException
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import java.io.File
import java.io.FileDescriptor
import java.io.IOException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.security.MessageDigest

/**
 * Shared AppFuse proxy + APK-fingerprinted persistent staging primitive for read-only
 * offset-0 mappable file descriptors (used by `:boss` `AssetFileProvider` and host
 * [ErofsArchive] entry FDs).
 */
object ProxyAssetFds {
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

    /**
     * Opens a read-only offset-0 mappable FD backed by AppFuse when available, falling back to a
     * persistent version-fingerprinted file under `<cacheDir>/<cacheSubdir>/<versionFingerprint>/`
     * when AppFuse is unavailable or rejects the required mapping mode.
     */
    @Throws(ErrnoException::class)
    fun openMappableProxyFd(
        context: Context,
        cacheSubdir: String,
        versionFingerprint: String,
        cacheKey: String,
        size: Long,
        requireSharedMapping: Boolean,
        openCallback: () -> ProxyFileDescriptorCallback,
        extractTo: (ParcelFileDescriptor) -> Long,
        cacheScope: String? = null,
        onFallback: ((ErrnoException) -> Unit)? = null,
    ): ParcelFileDescriptor {
        validateSegment(cacheSubdir, "cacheSubdir")
        if (cacheScope != null) validateSegment(cacheScope, "cacheScope")
        validateSegment(versionFingerprint, "versionFingerprint")
        require(cacheKey.isNotEmpty()) { "cacheKey must not be empty" }
        require(size >= 0L) { "size must be non-negative: $size" }

        val baseRoot = File(context.cacheDir, cacheSubdir)
        val cacheRoot = if (cacheScope != null) File(baseRoot, cacheScope) else baseRoot
        val proxy = try {
            openProxy(context, cacheKey, openCallback)
        } catch (error: ErrnoException) {
            return fallback(
                cacheRoot = cacheRoot,
                versionFingerprint = versionFingerprint,
                cacheKey = cacheKey,
                size = size,
                extractTo = extractTo,
                cause = error,
                onFallback = onFallback,
            )
        }
        return try {
            probeMapping(proxy, requireSharedMapping)
            reclaimStaging(cacheRoot)
            proxy
        } catch (error: ErrnoException) {
            runQuietly { proxy.close() }
            fallback(
                cacheRoot = cacheRoot,
                versionFingerprint = versionFingerprint,
                cacheKey = cacheKey,
                size = size,
                extractTo = extractTo,
                cause = error,
                onFallback = onFallback,
            )
        }
    }

    /** Computes a deterministic content-version fingerprint across the installed base and split APKs. */
    @Throws(ErrnoException::class)
    fun apkFingerprint(context: Context): String {
        val appInfo = context.applicationInfo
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
        pruneStaleStaging(cacheRoot, keep = versionFingerprint)
        return target
    }

    internal fun reclaimStaging(cacheRoot: File) {
        if (cacheRoot.exists()) {
            cacheRoot.deleteRecursively()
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
            openProxyFd(context, ParcelFileDescriptor.MODE_READ_ONLY, callback)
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
        cacheRoot: File,
        versionFingerprint: String,
        cacheKey: String,
        size: Long,
        extractTo: (ParcelFileDescriptor) -> Long,
        cause: ErrnoException,
        onFallback: ((ErrnoException) -> Unit)?,
    ): ParcelFileDescriptor {
        if (cause.errno !in APPFUSE_UNAVAILABLE) throw cause
        val descriptor = try {
            val target = stageFile(cacheRoot, versionFingerprint, cacheKey, size) { temp ->
                ParcelFileDescriptor.open(
                    temp,
                    ParcelFileDescriptor.MODE_WRITE_ONLY or ParcelFileDescriptor.MODE_TRUNCATE,
                ).use(extractTo)
            }
            ParcelFileDescriptor.open(target, ParcelFileDescriptor.MODE_READ_ONLY)
        } catch (error: ErrnoException) {
            throw error
        } catch (error: ErofsArchive.IoException) {
            throw ErrnoException("stage $cacheKey", error.errno, error)
        } catch (error: IOException) {
            val errno = (error.cause as? ErrnoException)?.errno ?: OsConstants.EIO
            throw ErrnoException("stage $cacheKey", errno, error)
        }
        onFallback?.invoke(cause)
        return descriptor
    }

    private fun pruneStaleStaging(cacheRoot: File, keep: String) {
        val entries = cacheRoot.listFiles() ?: return
        for (entry in entries) {
            if (entry.name != keep) {
                entry.deleteRecursively()
            }
        }
    }

    private fun validateSegment(value: String, field: String) {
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
}
