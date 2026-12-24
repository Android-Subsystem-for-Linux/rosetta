package com.github.asl.foundation.io

import android.content.Context
import android.content.pm.PackageManager
import android.content.res.AssetFileDescriptor
import android.system.ErrnoException
import android.system.Os
import android.util.Log
import androidx.core.util.AtomicFile
import com.github.asl.foundation.os.AppGlobals
import com.github.asl.foundation.split.ApkServiceLoader
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.StandardOpenOption
import java.util.concurrent.ConcurrentHashMap

/**
 * On-demand atomic extractor and orphan reclaimer for [ZstdBundle] archives stored in APK/Split
 * `assets/`.
 *
 * Consumers invoke [ensureReady] when their feature is actually activated (supporting dynamic Split
 * APK installs without process restart, stale `AssetManager` refresh, and automatic re-extraction
 * when the owning APK changes); `:boss` runs [pruneOrphans] asynchronously to reclaim directories
 * left behind by uninstalled Split APKs.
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
    fun ensureReady(
        bundle: ZstdBundle,
        context: Context = ApkServiceLoader.freshPackageContext(),
    ): File? = try {
        openAssetFd(context, bundle.assetPath).use { afd ->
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
        val installedIds = ApkServiceLoader.load(ZstdBundle::class.java)
            .mapTo(HashSet()) { it.id }
        pruneOrphans(rootDir, keepIds = installedIds)
    }

    internal fun ensureReady(
        rootDir: File,
        bundle: ZstdBundle,
        readyToken: String,
        extractToDir: (File) -> Unit,
    ): File? {
        requireSingleSegment(bundle.id, "bundleId")
        requireSingleSegment(bundle.version, "version")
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
                            pruneStaleSiblings(bundleRoot, keepName = bundle.version)
                            return versionDir
                        }
                        // Invalidate readiness first so an interrupted extract never leaves stale state.
                        AtomicFile(File(versionDir, READY_MARKER)).delete()
                        pruneStaleSiblings(bundleRoot, keepName = bundle.version)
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
        rootDir.listFiles()?.forEach { child ->
            if (child.isDirectory && !child.name.startsWith(".") && child.name !in keepIds) {
                child.deleteRecursively()
                File(rootDir, ".${child.name}.lock").delete()
            }
        }
    }

    private fun openAssetFd(context: Context, assetPath: String): AssetFileDescriptor = try {
        context.assets.openFd(assetPath)
    } catch (notFound: FileNotFoundException) {
        val refreshed = try {
            context.createPackageContext(context.packageName, 0)
        } catch (_: PackageManager.NameNotFoundException) {
            throw notFound
        }
        refreshed.assets.openFd(assetPath)
    }

    private fun defaultRootDir(): File =
        File(AppGlobals.application.noBackupFilesDir, ROOT_DIR_NAME)

    private fun requireSingleSegment(value: String, label: String) {
        require(value.isNotEmpty() && value != "." && value != ".." && '/' !in value) {
            "Invalid $label segment: '$value'"
        }
    }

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

    private fun pruneStaleSiblings(bundleRoot: File, keepName: String) {
        bundleRoot.listFiles()?.forEach { child ->
            if (child.name != keepName) {
                child.deleteRecursively()
            }
        }
    }
}
