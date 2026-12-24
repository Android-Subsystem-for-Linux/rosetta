package com.github.asl.foundation.io

import android.content.res.AssetManager
import androidx.core.util.AtomicFile
import com.facebook.soloader.DirectorySoSource
import com.facebook.soloader.SoLoader
import com.github.asl.foundation.os.AppGlobals
import java.io.File
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.Files
import java.nio.file.StandardOpenOption
import java.nio.file.attribute.PosixFilePermission
import java.util.concurrent.ConcurrentHashMap

/**
 * Reusable runtime manager for solid Zstd `.tar.zst` native-library bundles stored uncompressed in
 * APK/Split `assets/`.
 *
 * Extracts members atomically with mode `0400` (Android 17+ Safer Dynamic Code Loading compliant)
 * into `<noBackupFilesDir>/native-bundles/<bundleId>/<version>/` under in-process + cross-process
 * locks, lazily initializes [SoLoader] once per process with backup extraction disabled and system
 * namespace fallback enabled, and prepends a [DirectorySoSource] with `RESOLVE_DEPENDENCIES`.
 */
object CompressedNativeBundle {
    private const val ROOT_DIR_NAME = "native-bundles"
    private const val READY_MARKER = ".ready"
    private val WRITE_PERMISSIONS = setOf(
        PosixFilePermission.OWNER_WRITE,
        PosixFilePermission.GROUP_WRITE,
        PosixFilePermission.OTHERS_WRITE,
    )

    private val bundleLocks = ConcurrentHashMap<String, Any>()
    private val soLoaderLock = Any()
    private var soLoaderInitialized = false
    private val mountedDirs = HashSet<String>()

    /** Handle to a verified, mounted native-library bundle directory in the current process. */
    class Mounted internal constructor(val directory: File) {
        /** Returns the verified file [name] inside [directory], throwing if missing. */
        @Throws(IOException::class)
        fun file(name: String): File {
            val resolved = File(directory, name)
            if (!resolved.isFile) {
                throw IOException("Bundle file missing: ${resolved.absolutePath}")
            }
            return resolved
        }

        /** Loads a single library by short name (without `lib` prefix or `.so` suffix). */
        fun loadLibrary(shortName: String) {
            SoLoader.loadLibrary(shortName)
        }

        /** Loads an ordered list of libraries by short name via [SoLoader]. */
        fun loadLibraries(shortNames: Iterable<String>) {
            for (name in shortNames) {
                loadLibrary(name)
            }
        }
    }

    /**
     * Ensures the compressed native bundle at [assetPath] is atomically extracted as read-only
     * (`0400`) under `<noBackupFilesDir>/native-bundles/<bundleId>/<version>/` and mounted into
     * [SoLoader] for the current process.
     */
    @Throws(IOException::class)
    fun mount(
        assets: AssetManager,
        bundleId: String,
        version: String,
        assetPath: String,
        requiredFiles: Collection<String>,
        maxWindowLog: Int = ZstdTarExtractor.DEFAULT_MAX_WINDOW_LOG,
    ): Mounted = mount(
        rootDir = File(AppGlobals.application.noBackupFilesDir, ROOT_DIR_NAME),
        bundleId = bundleId,
        version = version,
        requiredFiles = requiredFiles,
    ) { destDir ->
        val extracted = ZstdTarExtractor.extractAsset(
            assets = assets,
            assetPath = assetPath,
            destDir = destDir,
            allowedNames = emptySet(),
            maxWindowLog = maxWindowLog,
            readOnly = true,
        )
        if (extracted.isEmpty()) {
            throw IOException("Bundle archive $assetPath contained no extracted files")
        }
    }

    @Throws(IOException::class)
    internal fun mount(
        rootDir: File,
        bundleId: String,
        version: String,
        requiredFiles: Collection<String>,
        extractToDir: (File) -> Unit,
    ): Mounted {
        val versionDir = extractIfNeeded(rootDir, bundleId, version, requiredFiles, extractToDir)
        registerSoSource(versionDir)
        return Mounted(versionDir)
    }

    @Throws(IOException::class)
    internal fun extractIfNeeded(
        rootDir: File,
        bundleId: String,
        version: String,
        requiredFiles: Collection<String>,
        extractToDir: (File) -> Unit,
    ): File {
        requireSingleSegment(bundleId, "bundleId")
        requireSingleSegment(version, "version")
        require(requiredFiles.isNotEmpty()) { "requiredFiles must not be empty" }

        val inProcessLock = bundleLocks.computeIfAbsent(bundleId) { Any() }
        synchronized(inProcessLock) {
            ensureDirectory(rootDir)
            val lockFile = File(rootDir, ".$bundleId.lock")
            FileChannel.open(
                lockFile.toPath(),
                StandardOpenOption.CREATE,
                StandardOpenOption.WRITE,
            ).use { channel ->
                channel.lock().use {
                    val bundleRoot = File(rootDir, bundleId)
                    val versionDir = File(bundleRoot, version)
                    if (isReadyAndIntact(versionDir, version, requiredFiles)) {
                        pruneStaleSiblings(bundleRoot, keepName = version)
                        return versionDir
                    }
                    reextract(bundleRoot, versionDir, version, requiredFiles, extractToDir)
                    return versionDir
                }
            }
        }
    }

    private fun reextract(
        bundleRoot: File,
        versionDir: File,
        version: String,
        requiredFiles: Collection<String>,
        extractToDir: (File) -> Unit,
    ) {
        // Invalidate readiness first so a crash mid-extraction never leaves a stale marker.
        AtomicFile(File(versionDir, READY_MARKER)).delete()
        pruneStaleSiblings(bundleRoot, keepName = version)
        versionDir.listFiles()?.forEach { it.deleteRecursively() }
        ensureDirectory(versionDir)

        extractToDir(versionDir)
        val broken = requiredFiles.filterNot { isIntactReadOnlyFile(versionDir, it) }
        if (broken.isNotEmpty()) {
            throw IOException("Incomplete or writable bundle files in $versionDir: $broken")
        }
        writeReadyMarker(versionDir, version)
    }

    private fun registerSoSource(directory: File) {
        val canonical = directory.canonicalFile
        synchronized(soLoaderLock) {
            if (!soLoaderInitialized) {
                SoLoader.init(
                    AppGlobals.application,
                    SoLoader.SOLOADER_DISABLE_BACKUP_SOSOURCE or
                        SoLoader.SOLOADER_ENABLE_SYSTEM_FALLBACK,
                )
                soLoaderInitialized = true
            }
            if (canonical.path !in mountedDirs) {
                SoLoader.prependSoSource(
                    DirectorySoSource(canonical, DirectorySoSource.RESOLVE_DEPENDENCIES),
                )
                mountedDirs.add(canonical.path)
            }
        }
    }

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
        expectedVersion: String,
        requiredFiles: Collection<String>,
    ): Boolean = readReadyMarker(versionDir) == expectedVersion &&
        requiredFiles.all { isIntactReadOnlyFile(versionDir, it) }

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
}
