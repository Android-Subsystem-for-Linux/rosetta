package com.github.asl.foundation.io

import android.util.Log
import androidx.core.util.AtomicFile
import com.github.asl.foundation.os.AppGlobals
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.foundation.split.SplitServiceCache
import java.io.File
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption
import java.nio.file.attribute.PosixFilePermission
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.withContext

/**
 * Discovers installed [ZstdBundle] SPIs across base and Split APKs, extracts them atomically as
 * read-only (`0400`) under `<noBackupFilesDir>/zstd-bundles/<id>/<version>/`, prunes superseded
 * versions and uninstalled orphan bundles, and provides read-only directory lookup.
 *
 * Intentionally has zero dependency on `SoLoader`; native library loading lives in
 * [NativeLibraryLoader].
 */
object ZstdBundles {
    private const val TAG = "ZstdBundles"
    private const val ROOT_DIR_NAME = "zstd-bundles"
    private const val READY_MARKER = ".ready"
    private val WRITE_PERMISSIONS = setOf(
        PosixFilePermission.OWNER_WRITE,
        PosixFilePermission.GROUP_WRITE,
        PosixFilePermission.OTHERS_WRITE,
    )

    private val discovered by lazy {
        SplitServiceCache.discover(ZstdBundle::class.java) { it }
    }
    private val bundleLocks = ConcurrentHashMap<String, Any>()

    @Volatile
    private var lastSyncedFingerprint: String? = null

    /**
     * Discovers and extracts all applicable [ZstdBundle] SPIs in parallel on [Dispatchers.IO].
     *
     * Per-bundle failures are isolated and logged (leaving no `.ready` marker) so an optional
     * split bundle failure such as `ENOSPC` never blocks process startup.
     */
    suspend fun extractAll() {
        val bundles = withContext(Dispatchers.IO) { discovered.get(checkLive = true) }
        val freshContext = ApkServiceLoader.freshPackageContext()
        val rootDir = defaultRootDir()
        extractAll(rootDir = rootDir, bundles = bundles) { bundle, destDir ->
            val extracted = ZstdTarExtractor.extractAsset(
                assets = freshContext.assets,
                assetPath = bundle.assetPath,
                destDir = destDir,
                allowedNames = emptySet(),
                maxWindowLog = bundle.maxWindowLog,
                readOnly = true,
            )
            if (extracted.isEmpty()) {
                throw IOException("Bundle archive ${bundle.assetPath} contained no files")
            }
        }
        lastSyncedFingerprint = ApkServiceLoader.inMemorySplitFingerprint()
    }

    /** Re-runs [extractAll] only when installed Split APKs changed since the last sync. */
    suspend fun syncIfSplitsChanged() {
        if (lastSyncedFingerprint == ApkServiceLoader.inMemorySplitFingerprint()) return
        extractAll()
    }

    /** Returns the verified extracted directory for [bundleId], or `null` if unavailable. */
    fun readyDir(bundleId: String): File? {
        val bundle = discovered.get().firstOrNull { it.id == bundleId }
            ?: discovered.get(checkLive = true).firstOrNull { it.id == bundleId }
            ?: return null
        return readyDir(defaultRootDir(), bundle)
    }

    /** Returns all verified extracted directories whose [ZstdBundle.containsNativeLibs] is true. */
    fun readyNativeDirs(): List<File> {
        val rootDir = defaultRootDir()
        return discovered.get()
            .filter { it.containsNativeLibs }
            .mapNotNull { bundle -> readyDir(rootDir, bundle) }
    }

    internal suspend fun extractAll(
        rootDir: File,
        bundles: Collection<ZstdBundle>,
        extractToDir: (ZstdBundle, File) -> Unit,
    ) = withContext(Dispatchers.IO) {
        val applicable = bundles.filter { bundle ->
            try {
                bundle.isApplicable()
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Throwable) {
                Log.w(TAG, "ZstdBundle ${bundle.id} applicability check failed", err)
                false
            }
        }
        pruneOrphanBundles(rootDir, keepIds = applicable.mapTo(HashSet()) { it.id })
        if (applicable.isEmpty()) return@withContext

        coroutineScope {
            applicable.map { bundle ->
                async {
                    try {
                        extractOne(rootDir, bundle, extractToDir)
                    } catch (cancel: CancellationException) {
                        throw cancel
                    } catch (err: Throwable) {
                        Log.e(
                            TAG,
                            "Failed to extract ZstdBundle ${bundle.id}@${bundle.version}",
                            err,
                        )
                    }
                }
            }.awaitAll()
        }
        Unit
    }

    internal fun readyDir(rootDir: File, bundle: ZstdBundle): File? {
        val versionDir = File(File(rootDir, bundle.id), bundle.version)
        return versionDir.takeIf { isReadyAndIntact(it, bundle) }
    }

    private fun extractOne(
        rootDir: File,
        bundle: ZstdBundle,
        extractToDir: (ZstdBundle, File) -> Unit,
    ) {
        requireSingleSegment(bundle.id, "bundleId")
        requireSingleSegment(bundle.version, "version")
        require(bundle.requiredFiles.isNotEmpty()) { "Bundle ${bundle.id} requiredFiles is empty" }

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
                    if (isReadyAndIntact(versionDir, bundle)) {
                        pruneStaleSiblings(bundleRoot, keepName = bundle.version)
                        return
                    }
                    // Invalidate readiness first so a crash mid-extraction never leaves stale state.
                    AtomicFile(File(versionDir, READY_MARKER)).delete()
                    pruneStaleSiblings(bundleRoot, keepName = bundle.version)
                    versionDir.listFiles()?.forEach { it.deleteRecursively() }
                    ensureDirectory(versionDir)

                    extractToDir(bundle, versionDir)
                    val broken = bundle.requiredFiles.filterNot {
                        isIntactReadOnlyFile(versionDir, it)
                    }
                    if (broken.isNotEmpty()) {
                        throw IOException(
                            "Incomplete or writable bundle files in $versionDir: $broken",
                        )
                    }
                    writeReadyMarker(versionDir, bundle.version)
                }
            }
        }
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

    private fun isReadyAndIntact(versionDir: File, bundle: ZstdBundle): Boolean =
        readReadyMarker(versionDir) == bundle.version &&
            bundle.requiredFiles.all { isIntactReadOnlyFile(versionDir, it) }

    private fun isIntactReadOnlyFile(dir: File, name: String): Boolean {
        val target = File(dir, name)
        if (!target.isFile || target.length() <= 0L) return false
        return runCatching {
            val perms = Files.getPosixFilePermissions(target.toPath())
            PosixFilePermission.OWNER_READ in perms && perms.none { it in WRITE_PERMISSIONS }
        }.getOrDefault(false)
    }

    private fun readReadyMarker(dir: File): String? {
        val marker = File(dir, READY_MARKER)
        if (!marker.isFile) return null
        return runCatching { AtomicFile(marker).readFully().decodeToString().trim() }.getOrNull()
    }

    private fun writeReadyMarker(dir: File, version: String) {
        val atomic = AtomicFile(File(dir, READY_MARKER))
        val stream = atomic.startWrite()
        try {
            stream.write(version.encodeToByteArray())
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

    private fun pruneOrphanBundles(rootDir: File, keepIds: Set<String>) {
        rootDir.listFiles()?.forEach { child ->
            if (child.isDirectory && !child.name.startsWith(".") && child.name !in keepIds) {
                child.deleteRecursively()
            }
        }
    }
}
