package com.github.asl.foundation.io

import android.content.Context
import android.system.ErrnoException
import android.system.Os
import android.util.Log
import androidx.core.util.AtomicFile
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.ApkServiceLoader
import java.io.File
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.channels.OverlappingFileLockException
import java.nio.file.StandardOpenOption
import java.util.concurrent.ConcurrentHashMap

/**
 * On-demand atomic extractor and orphan reclaimer for [ZstdBundle] archives stored in APK/Split
 * `assets/`.
 *
 * Consumers invoke [ensureReady] when their feature is actually activated (supporting dynamic Split
 * APK installs without process restart, stale `AssetManager` refresh, and automatic re-extraction
 * when the owning APK changes); host apps may invoke [pruneOrphans] asynchronously to reclaim
 * directories left behind by uninstalled Split APKs.
 */
object ZstdBundles {
    private const val TAG = "ZstdBundles"
    private const val ROOT_DIR_NAME = "zstd-bundles"
    private const val READY_MARKER = ".ready"

    private val bundleLocks = ConcurrentHashMap<String, Any>()

    /**
     * Ensures [bundle] is atomically extracted under `<noBackupFilesDir>/zstd-bundles/<id>/<ver>/`
     * and matches the currently installed archive's APK stat fingerprint.
     *
     * Returns the ready directory, or `null` if extraction fails (logging the error and leaving no
     * `.ready` marker so future calls retry cleanly).
     */
    fun ensureReady(bundle: ZstdBundle, context: Context = ProcessContext.application): File? =
        try {
            ProcessContext.openAssetFd(bundle.assetPath, context).use { afd ->
                if (afd.length < 0L) {
                    throw IOException("Asset ${bundle.assetPath} has unknown length")
                }
                val stat = Os.fstat(afd.fileDescriptor)
                val readyToken = "${bundle.version}:${afd.startOffset}:${afd.length}:" +
                    "${stat.st_dev}:${stat.st_ino}:${stat.st_mtim.tv_sec}:${stat.st_mtim.tv_nsec}"
                ensureReady(
                    rootDir = defaultRootDir(),
                    bundle = bundle,
                    readyToken = readyToken,
                ) { destDir ->
                    val extracted = ZstdTarExtractor.extract(
                        source = afd.parcelFileDescriptor,
                        startOffset = afd.startOffset,
                        length = afd.length,
                        destDir = destDir,
                        allowedNames = emptySet(),
                        maxWindowLog = bundle.maxWindowLog,
                    )
                    if (extracted.isEmpty()) {
                        throw IOException("Bundle archive ${bundle.assetPath} contained no files")
                    }
                }
            }
        } catch (err: IOException) {
            Log.e(TAG, "Failed to prepare ZstdBundle ${bundle.id}@${bundle.version}", err)
            null
        } catch (err: ErrnoException) {
            Log.e(TAG, "Failed to stat ZstdBundle ${bundle.id}@${bundle.version}", err)
            null
        }

    /**
     * Deletes extracted bundle directories whose owning Split APK is no longer installed.
     *
     * Short-circuits with zero SPI discovery when `no_backup/zstd-bundles/` has no subdirectories.
     */
    fun pruneOrphans() {
        val rootDir = defaultRootDir()
        val hasBundles = rootDir.listFiles()
            ?.any { it.isDirectory && !it.name.startsWith(".") } == true
        if (!hasBundles) return
        pruneOrphans(rootDir) {
            ApkServiceLoader.load(ZstdBundle::class.java).mapTo(HashSet()) { it.id }
        }
    }

    internal fun ensureReady(
        rootDir: File,
        bundle: ZstdBundle,
        readyToken: String,
        extractToDir: (File) -> Unit,
    ): File? {
        AssetSlices.validateSegment(bundle.id, "bundleId")
        AssetSlices.validateSegment(bundle.version, "version")
        require(bundle.requiredFiles.isNotEmpty()) { "Bundle ${bundle.id} requiredFiles is empty" }

        return try {
            val inProcessLock = bundleLocks.computeIfAbsent(bundle.id) { Any() }
            synchronized(inProcessLock) {
                ensureDirectory(rootDir)
                val lockFile = File(rootDir, ".${bundle.id}.lock")
                FileChannel.open(
                    lockFile.toPath(),
                    StandardOpenOption.CREATE,
                    StandardOpenOption.WRITE,
                ).use { channel ->
                    channel.lock().use { _ ->
                        val bundleRoot = File(rootDir, bundle.id)
                        val versionDir = File(bundleRoot, bundle.version)
                        if (isReadyAndIntact(versionDir, readyToken, bundle)) {
                            AssetSlices.pruneStaleChildren(bundleRoot, keepName = bundle.version)
                            return versionDir
                        }
                        // Invalidate readiness first so an interrupted extract never leaves stale state.
                        AtomicFile(File(versionDir, READY_MARKER)).delete()
                        AssetSlices.pruneStaleChildren(bundleRoot, keepName = bundle.version)
                        versionDir.listFiles()?.forEach { it.deleteRecursively() }
                        ensureDirectory(versionDir)

                        extractToDir(versionDir)
                        val missing =
                            bundle.requiredFiles.filterNot { isIntactFile(versionDir, it) }
                        if (missing.isNotEmpty()) {
                            throw IOException("Incomplete bundle files in $versionDir: $missing")
                        }
                        writeReadyMarker(versionDir, readyToken)
                        versionDir
                    }
                }
            }
        } catch (err: IOException) {
            Log.e(TAG, "Failed to extract ZstdBundle ${bundle.id}@${bundle.version}", err)
            null
        }
    }

    internal fun pruneOrphans(rootDir: File, keepIds: Set<String>) {
        pruneOrphans(rootDir) { keepIds }
    }

    internal fun pruneOrphans(rootDir: File, installedIdsProvider: () -> Set<String>) {
        val initialIds = installedIdsProvider()
        rootDir.listFiles()?.forEach { child ->
            if (!child.isDirectory || child.name.startsWith(".")) return@forEach
            val id = child.name
            if (id in initialIds) return@forEach
            val inProcessLock = bundleLocks.computeIfAbsent(id) { Any() }
            synchronized(inProcessLock) {
                val lockFile = File(rootDir, ".$id.lock")
                try {
                    FileChannel.open(
                        lockFile.toPath(),
                        StandardOpenOption.CREATE,
                        StandardOpenOption.WRITE,
                    ).use { channel ->
                        val fileLock = try {
                            channel.tryLock()
                        } catch (_: OverlappingFileLockException) {
                            null
                        } ?: return@synchronized
                        fileLock.use {
                            // Re-check SPI inside both locks so a concurrent Split install wins.
                            if (id !in installedIdsProvider()) {
                                child.deleteRecursively()
                            }
                        }
                    }
                } catch (err: IOException) {
                    Log.w(TAG, "Failed to prune orphan ZstdBundle $id", err)
                }
            }
        }
    }

    private fun defaultRootDir(): File =
        File(ProcessContext.application.noBackupFilesDir, ROOT_DIR_NAME)

    private fun ensureDirectory(dir: File) {
        if (dir.isDirectory) return
        if (!dir.mkdirs() && !dir.isDirectory) {
            throw IOException("Failed to create directory: ${dir.absolutePath}")
        }
    }

    private fun isReadyAndIntact(
        versionDir: File,
        expectedToken: String,
        bundle: ZstdBundle,
    ): Boolean = readReadyMarker(versionDir) == expectedToken &&
        bundle.requiredFiles.all { isIntactFile(versionDir, it) }

    private fun isIntactFile(dir: File, name: String): Boolean {
        val target = File(dir, name)
        return target.isFile && target.length() > 0L
    }

    private fun readReadyMarker(dir: File): String? {
        val marker = File(dir, READY_MARKER)
        if (!marker.isFile) return null
        return runCatching { AtomicFile(marker).readFully().decodeToString().trim() }.getOrNull()
    }

    private fun writeReadyMarker(dir: File, token: String) {
        val atomic = AtomicFile(File(dir, READY_MARKER))
        val stream = atomic.startWrite()
        try {
            stream.write(token.encodeToByteArray())
            atomic.finishWrite(stream)
        } catch (err: Throwable) {
            atomic.failWrite(stream)
            throw err
        }
    }
}
