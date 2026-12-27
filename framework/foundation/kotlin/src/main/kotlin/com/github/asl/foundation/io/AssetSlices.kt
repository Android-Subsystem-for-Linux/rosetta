package com.github.asl.foundation.io

import android.app.Application
import android.content.Context
import android.content.pm.ApplicationInfo
import android.os.ParcelFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import com.github.asl.foundation.os.ProcessContext
import java.io.Closeable
import java.io.File
import java.io.FileDescriptor
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InterruptedIOException
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.NoSuchFileException
import java.nio.file.StandardCopyOption
import java.nio.file.StandardOpenOption
import java.security.MessageDigest
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutionException
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference

/**
 * Direct-mmap EROFS slice resolver, single-flight [Pool], and fingerprinted staging fallback for
 * 16 KiB ELF64-wrapped EROFS images packed at `lib/arm64-v8a/libasl.erofs.<dotted>.so`.
 */
object AssetSlices {
    private const val TAG = "AssetSlices"
    private const val DEFAULT_CACHE_SUBDIR = "asset-fd"
    private const val LEGACY_ENTRY_CACHE_SUBDIR = "erofs-entry-fd"
    private const val FINGERPRINT_HEX_LEN = 32

    private val MMAP_FALLBACK_ERRNOS: Set<Int> = setOf(
        OsConstants.EACCES,
        OsConstants.EPERM,
        OsConstants.ENODEV,
        OsConstants.EOPNOTSUPP,
        OsConstants.ENOSYS,
        OsConstants.EINVAL,
    )

    private val reportedFallbacks = ConcurrentHashMap.newKeySet<String>()
    private val defaultResolver = Resolver(
        isProcessApplication = { context ->
            (context.applicationContext ?: context).let {
                it is Application && it === ProcessContext.application
            }
        },
        liveAppInfoProvider = { context -> ProcessContext.liveApplicationInfo(context) },
        pageSizeProvider = { Os.sysconf(OsConstants._SC_PAGESIZE) },
        mmapProbe = ::probeMapping,
        statFingerprintProvider = ::hostStatFingerprint,
        openPfd = ::openReadOnlyPfd,
    )

    /**
     * Thread-safe single-flight cache of shared read-only [AssetSlice]s.
     * Failed creations are evicted so later callers retry; [close] closes published and in-flight
     * slices without blocking waiters.
     */
    class Pool : Closeable {
        private val entries = ConcurrentHashMap<String, CompletableFuture<AssetSlice>>()
        private val closed = AtomicBoolean()

        /** Returns the cached [AssetSlice] for [key], invoking [opener] at most once. */
        @Throws(IOException::class)
        fun getOrOpen(key: String, opener: () -> AssetSlice): AssetSlice {
            if (closed.get()) throw IOException("AssetSlice pool closed: $key")
            entries[key]?.let { return awaitEntry(key, it) }
            val pending = CompletableFuture<AssetSlice>()
            val existing = entries.putIfAbsent(key, pending)
            if (existing != null) return awaitEntry(key, existing)
            if (closed.get()) {
                entries.remove(key, pending)
                val error = IOException("AssetSlice pool closed: $key")
                pending.completeExceptionally(error)
                throw error
            }
            return try {
                val created = opener()
                if (closed.get()) {
                    runQuietly { created.close() }
                    entries.remove(key, pending)
                    val error = IOException("AssetSlice pool closed: $key")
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
        fun dup(key: String, opener: () -> AssetSlice): AssetSlice = getOrOpen(key, opener).dup()

        override fun close() {
            if (!closed.compareAndSet(false, true)) return
            val snapshot = entries.values.toList()
            entries.clear()
            for (entry in snapshot) {
                entry.thenAccept { slice -> runQuietly { slice.close() } }
            }
        }

        // Unwraps CompletableFuture's ExecutionException directly to its original cause.
        @Suppress("SwallowedException")
        private fun awaitEntry(key: String, future: CompletableFuture<AssetSlice>): AssetSlice =
            try {
                future.get()
            } catch (error: ExecutionException) {
                when (val cause = error.cause) {
                    is IOException -> throw cause
                    is ErrnoException -> throw cause
                    is RuntimeException -> throw cause
                    is Error -> throw cause
                    else -> throw IOException("Opening $key failed", cause ?: error)
                }
            } catch (error: InterruptedException) {
                Thread.currentThread().interrupt()
                throw InterruptedIOException("Opening shared slice for $key interrupted").apply {
                    initCause(error)
                }
            }
    }

    /** Validates a bijective logical EROFS image name (e.g. `"fonts.erofs"`, `"features/graphics.erofs"`). */
    fun validateImageName(imageName: String) {
        ApkErofsLocator.validateImageName(imageName)
    }

    /**
     * Opens a read-only mappable [AssetSlice] for logical EROFS image [imageName].
     *
     * Prefers zero-copy direct mapping from `nativeLibraryDir` or a page-aligned `ZIP_STORED`
     * APK/Split entry, falling back to an atomically staged raw EROFS payload under
     * `<cacheDir>/<cacheSubdir>/` only when compressed, unaligned, or `mmap` is rejected.
     */
    @Throws(IOException::class, ErrnoException::class)
    fun openErofsSlice(
        context: Context = ProcessContext.application,
        imageName: String,
        cacheSubdir: String = DEFAULT_CACHE_SUBDIR,
        requireSharedMapping: Boolean = true,
    ): AssetSlice = defaultResolver.openErofsSlice(
        context = context,
        imageName = imageName,
        cacheSubdir = cacheSubdir,
        requireSharedMapping = requireSharedMapping,
    )

    /**
     * Resolves the filesystem [AssetSliceLocation] `(path, offset, length)` for logical EROFS
     * image [imageName] without leaving an open descriptor behind.
     */
    @Throws(IOException::class, ErrnoException::class)
    fun locateErofsSlice(
        context: Context = ProcessContext.application,
        imageName: String,
        cacheSubdir: String = DEFAULT_CACHE_SUBDIR,
    ): AssetSliceLocation = defaultResolver.locateErofsSlice(
        context = context,
        imageName = imageName,
        cacheSubdir = cacheSubdir,
    )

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

    private fun probeMapping(
        fd: FileDescriptor,
        offset: Long,
        pageSize: Long,
        requireSharedMapping: Boolean,
    ) {
        val flags = if (requireSharedMapping) OsConstants.MAP_SHARED else OsConstants.MAP_PRIVATE
        Os.munmap(Os.mmap(0, pageSize, OsConstants.PROT_READ, flags, fd, offset), pageSize)
    }

    private fun hostStatFingerprint(file: File, fd: FileDescriptor): String {
        val stat = Os.fstat(fd)
        return "${stat.st_dev}:${stat.st_ino}:${stat.st_size}:" +
            "${stat.st_mtim.tv_sec}:${stat.st_mtim.tv_nsec}"
    }

    private fun openReadOnlyPfd(file: File): ParcelFileDescriptor =
        ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY)

    private fun apkPathsOf(info: ApplicationInfo?): List<String> {
        if (info == null) return emptyList()
        val paths = ArrayList<String>()
        info.sourceDir?.takeIf { it.isNotEmpty() }?.let { paths.add(it) }
        info.splitSourceDirs
            ?.filter { it.isNotEmpty() }
            ?.sorted()
            ?.let { paths.addAll(it) }
        return paths
    }

    private fun apkFingerprintOf(paths: List<String>): String = paths.joinToString("\u0000")

    private fun isEnoent(error: Throwable): Boolean = error is FileNotFoundException ||
        error is NoSuchFileException ||
        (error is ErrnoException && error.errno == OsConstants.ENOENT)

    internal class Resolver(
        private val isProcessApplication: (Context) -> Boolean,
        private val liveAppInfoProvider: (Context) -> ApplicationInfo?,
        private val pageSizeProvider: () -> Long,
        private val mmapProbe: (FileDescriptor, Long, Long, Boolean) -> Unit,
        private val statFingerprintProvider: (File, FileDescriptor) -> String,
        private val openPfd: (File) -> ParcelFileDescriptor,
    ) {
        private class ApkIndex(val fingerprint: String, val entryToApkPath: Map<String, String>)

        private data class ResolvedSlice(val slice: AssetSlice?, val location: AssetSliceLocation)

        private val cachedIndex = AtomicReference<ApkIndex?>(null)

        fun openErofsSlice(
            context: Context,
            imageName: String,
            cacheSubdir: String,
            requireSharedMapping: Boolean,
        ): AssetSlice {
            val resolved = resolve(
                context = context,
                imageName = imageName,
                cacheSubdir = cacheSubdir,
                requireSharedMapping = requireSharedMapping,
                keepDescriptor = true,
            )
            return checkNotNull(resolved.slice) {
                "Internal error: descriptor missing for $imageName"
            }
        }

        fun locateErofsSlice(
            context: Context,
            imageName: String,
            cacheSubdir: String,
        ): AssetSliceLocation = resolve(
            context = context,
            imageName = imageName,
            cacheSubdir = cacheSubdir,
            requireSharedMapping = true,
            keepDescriptor = false,
        ).location

        private fun resolve(
            context: Context,
            imageName: String,
            cacheSubdir: String,
            requireSharedMapping: Boolean,
            keepDescriptor: Boolean,
        ): ResolvedSlice {
            val soName = ApkErofsLocator.soFileName(imageName)
            val entryName = ApkErofsLocator.apkEntryName(imageName)
            validateSegment(cacheSubdir, "cacheSubdir")

            val cacheDir = context.cacheDir
            val cacheScope = sha256Hex(imageName)
            val cacheRoot = File(File(cacheDir, cacheSubdir), cacheScope)
            val pageSize = pageSizeProvider()
            val isProcessApp = isProcessApplication(context)
            var currentInfo = context.applicationInfo

            // (1) Extracted nativeLibraryDir fast path + (2) fingerprint-cached APK index.
            var retriedLive = false
            while (true) {
                currentInfo?.nativeLibraryDir?.takeIf { it.isNotEmpty() }?.let { libDir ->
                    val soFile = File(libDir, soName)
                    if (soFile.isFile) {
                        return resolveNativeLibFile(
                            soFile = soFile,
                            imageName = imageName,
                            cacheDir = cacheDir,
                            cacheSubdir = cacheSubdir,
                            cacheScope = cacheScope,
                            cacheRoot = cacheRoot,
                            pageSize = pageSize,
                            requireSharedMapping = requireSharedMapping,
                            keepDescriptor = keepDescriptor,
                        )
                    }
                }
                val apkPath = findApkPath(currentInfo, entryName, isProcessApp)
                if (apkPath != null) {
                    try {
                        return resolveFromApk(
                            apkFile = File(apkPath),
                            imageName = imageName,
                            entryName = entryName,
                            cacheDir = cacheDir,
                            cacheSubdir = cacheSubdir,
                            cacheScope = cacheScope,
                            cacheRoot = cacheRoot,
                            pageSize = pageSize,
                            requireSharedMapping = requireSharedMapping,
                            keepDescriptor = keepDescriptor,
                        )
                    } catch (error: Exception) {
                        if (!retriedLive && isProcessApp && isEnoent(error)) {
                            cachedIndex.set(null)
                            val refreshed = liveAppInfoProvider(context)
                            if (refreshed != null) {
                                currentInfo = refreshed
                                retriedLive = true
                                continue
                            }
                        }
                        throw error
                    }
                }
                if (!retriedLive && isProcessApp) {
                    val refreshed = liveAppInfoProvider(context)
                    if (refreshed != null) {
                        currentInfo = refreshed
                        cachedIndex.set(null)
                        retriedLive = true
                        continue
                    }
                }
                throw FileNotFoundException(
                    "EROFS library $entryName (for $imageName) not found in nativeLibraryDir or APKs",
                )
            }
        }

        private fun findApkPath(
            appInfo: ApplicationInfo?,
            entryName: String,
            isProcessApp: Boolean,
        ): String? {
            val paths = apkPathsOf(appInfo)
            if (paths.isEmpty()) return null
            val fingerprint = apkFingerprintOf(paths)
            if (isProcessApp) {
                cachedIndex.get()?.takeIf { it.fingerprint == fingerprint }?.let {
                    return it.entryToApkPath[entryName]
                }
                val rebuilt = buildApkIndex(fingerprint, paths)
                cachedIndex.set(rebuilt)
                return rebuilt.entryToApkPath[entryName]
            }
            return buildApkIndex(fingerprint, paths).entryToApkPath[entryName]
        }

        private fun buildApkIndex(fingerprint: String, apkPaths: List<String>): ApkIndex {
            val map = LinkedHashMap<String, String>()
            for (path in apkPaths) {
                val apkFile = File(path)
                if (!apkFile.isFile) continue
                for (entry in ApkErofsLocator.scanErofsEntries(apkFile)) {
                    map.putIfAbsent(entry, path)
                }
            }
            return ApkIndex(fingerprint, map)
        }

        private fun resolveNativeLibFile(
            soFile: File,
            imageName: String,
            cacheDir: File,
            cacheSubdir: String,
            cacheScope: String,
            cacheRoot: File,
            pageSize: Long,
            requireSharedMapping: Boolean,
            keepDescriptor: Boolean,
        ): ResolvedSlice {
            val pfd = openPfd(soFile)
            var handedOff = false
            try {
                val payload = FileChannel.open(soFile.toPath(), StandardOpenOption.READ).use { ch ->
                    ApkErofsLocator.parseErofsElfNote(ch, 0L, ch.size())
                }
                if (payload.offset % pageSize == 0L) {
                    val mmapError =
                        tryMmapProbe(
                            pfd.fileDescriptor,
                            payload.offset,
                            pageSize,
                            requireSharedMapping,
                        )
                    if (mmapError == null) {
                        reclaimAllStaging(cacheDir, cacheSubdir, cacheScope)
                        val location = AssetSliceLocation(soFile.path, payload.offset, payload.size)
                        if (keepDescriptor) {
                            handedOff = true
                            return ResolvedSlice(
                                AssetSlice(pfd, payload.offset, payload.size),
                                location,
                            )
                        }
                        return ResolvedSlice(null, location)
                    }
                    logFallback(
                        cacheSubdir,
                        imageName,
                        "nativeLibraryDir mmap errno=${mmapError.errno}",
                    )
                } else {
                    logFallback(
                        cacheSubdir,
                        imageName,
                        "nativeLibraryDir offset=${payload.offset} not aligned to $pageSize",
                    )
                }
                val fileFp = statFingerprintProvider(soFile, pfd.fileDescriptor)
                val fingerprint = sha256Hex("$fileFp:0:${soFile.length()}:${soFile.length()}:0")
                val target = stageFile(cacheRoot, fingerprint, imageName, payload.size) { temp ->
                    ApkErofsLocator.extractFilePayload(soFile, payload, temp)
                }
                return openStagedSlice(target, payload.size, keepDescriptor)
            } finally {
                if (!handedOff) runQuietly { pfd.close() }
            }
        }

        private fun resolveFromApk(
            apkFile: File,
            imageName: String,
            entryName: String,
            cacheDir: File,
            cacheSubdir: String,
            cacheScope: String,
            cacheRoot: File,
            pageSize: Long,
            requireSharedMapping: Boolean,
            keepDescriptor: Boolean,
        ): ResolvedSlice {
            val entry = FileChannel.open(apkFile.toPath(), StandardOpenOption.READ).use { channel ->
                ApkErofsLocator.findZipEntry(channel, channel.size(), entryName)
                    ?: throw FileNotFoundException("Entry $entryName missing from ${apkFile.path}")
            }
            val pfd = openPfd(apkFile)
            var handedOff = false
            try {
                val payload: ApkErofsLocator.ErofsPayloadRange
                val fallbackReason: String
                if (entry.method == ApkErofsLocator.ZIP_STORED) {
                    payload =
                        FileChannel.open(apkFile.toPath(), StandardOpenOption.READ).use { ch ->
                            ApkErofsLocator.parseErofsElfNote(
                                ch,
                                entry.dataOffset,
                                entry.uncompSize,
                            )
                        }
                    val sliceOffset = entry.dataOffset + payload.offset
                    if (sliceOffset % pageSize == 0L) {
                        val mmapError = tryMmapProbe(
                            pfd.fileDescriptor,
                            sliceOffset,
                            pageSize,
                            requireSharedMapping,
                        )
                        if (mmapError == null) {
                            reclaimAllStaging(cacheDir, cacheSubdir, cacheScope)
                            val location =
                                AssetSliceLocation(apkFile.path, sliceOffset, payload.size)
                            if (keepDescriptor) {
                                handedOff = true
                                return ResolvedSlice(
                                    AssetSlice(pfd, sliceOffset, payload.size),
                                    location,
                                )
                            }
                            return ResolvedSlice(null, location)
                        }
                        fallbackReason = "mmap errno=${mmapError.errno}"
                    } else {
                        fallbackReason = "offset=$sliceOffset not aligned to $pageSize"
                    }
                } else {
                    payload = ApkErofsLocator.readDeflatedErofsHeader(apkFile, entryName)
                    fallbackReason = "zip method=${entry.method}"
                }
                val fileFp = statFingerprintProvider(apkFile, pfd.fileDescriptor)
                val fingerprint = sha256Hex(
                    "$fileFp:${entry.lfhOffset}:${entry.compSize}:${entry.uncompSize}:${entry.crc32}",
                )
                val target = stageFile(cacheRoot, fingerprint, imageName, payload.size) { temp ->
                    if (entry.method == ApkErofsLocator.ZIP_STORED) {
                        ApkErofsLocator.extractStoredPayload(apkFile, entry, payload, temp)
                    } else {
                        ApkErofsLocator.extractDeflatedPayload(apkFile, entryName, payload, temp)
                    }
                }
                logFallback(cacheSubdir, imageName, fallbackReason)
                return openStagedSlice(target, payload.size, keepDescriptor)
            } finally {
                if (!handedOff) runQuietly { pfd.close() }
            }
        }

        private fun openStagedSlice(
            target: File,
            payloadSize: Long,
            keepDescriptor: Boolean,
        ): ResolvedSlice {
            val location = AssetSliceLocation(target.path, 0L, payloadSize)
            if (!keepDescriptor) return ResolvedSlice(null, location)
            return ResolvedSlice(AssetSlice(openPfd(target), 0L, payloadSize), location)
        }

        private fun tryMmapProbe(
            fd: FileDescriptor,
            offset: Long,
            pageSize: Long,
            requireSharedMapping: Boolean,
        ): ErrnoException? = try {
            mmapProbe(fd, offset, pageSize, requireSharedMapping)
            null
        } catch (error: ErrnoException) {
            if (error.errno in MMAP_FALLBACK_ERRNOS) error else throw error
        }

        private fun reclaimAllStaging(cacheDir: File, cacheSubdir: String, cacheScope: String) {
            reclaimStaging(File(File(cacheDir, cacheSubdir), cacheScope))
            reclaimStaging(File(cacheDir, LEGACY_ENTRY_CACHE_SUBDIR))
        }

        private fun logFallback(cacheSubdir: String, imageName: String, reason: String) {
            if (reportedFallbacks.add("$cacheSubdir/$imageName")) {
                Log.i(TAG, "改用 cache 缓存副本: $cacheSubdir/$imageName ($reason)")
            }
        }
    }
}
