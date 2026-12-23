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
    private const val READY_MARKER_NEW = ".ready.new"
    private const val READY_MARKER_BACKUP = ".ready.bak"
    private val SAFE_SEGMENT_REGEX = Regex("^[A-Za-z0-9][A-Za-z0-9._-]*$")
    private val WRITE_PERMISSIONS = setOf(
        PosixFilePermission.OWNER_WRITE,
        PosixFilePermission.GROUP_WRITE,
        PosixFilePermission.OTHERS_WRITE,
    )

    /** Handle to a verified, mounted native-library bundle directory in the current process. */
    class Mounted internal constructor(
        val directory: File,
        private val loadShortName: (String) -> Unit,
    ) {
        /** Returns the verified file [name] inside [directory], throwing if missing. */
        @Throws(IOException::class)
        fun file(name: String): File {
            validateFileName(name)
            val resolved = File(directory, name)
            if (!resolved.isFile) {
                throw IOException("Bundle file missing: ${resolved.absolutePath}")
            }
            return resolved
        }

        /** Loads a single library by short name (without `lib` prefix or `.so` suffix). */
        fun loadLibrary(shortName: String) {
            validateShortName(shortName)
            loadShortName(shortName)
        }

        /** Loads an ordered list of libraries by short name via [SoLoader]. */
        fun loadLibraries(shortNames: Iterable<String>) {
            for (name in shortNames) {
                loadLibrary(name)
            }
        }
    }

    internal interface LoaderBackend {
        @Throws(IOException::class)
        fun ensureMounted(directory: File)

        fun loadLibrary(shortName: String)
    }

    private object SoLoaderBackend : LoaderBackend {
        private val lock = Any()
        private var initialized = false
        private val mountedDirs = HashSet<String>()

        override fun ensureMounted(directory: File) {
            val canonical = directory.canonicalFile
            val key = canonical.path
            synchronized(lock) {
                if (!initialized) {
                    SoLoader.init(
                        AppGlobals.application,
                        SoLoader.SOLOADER_DISABLE_BACKUP_SOSOURCE or
                            SoLoader.SOLOADER_ENABLE_SYSTEM_FALLBACK,
                    )
                    initialized = true
                }
                if (key !in mountedDirs) {
                    SoLoader.prependSoSource(
                        DirectorySoSource(canonical, DirectorySoSource.RESOLVE_DEPENDENCIES),
                    )
                    mountedDirs.add(key)
                }
            }
        }

        override fun loadLibrary(shortName: String) {
            SoLoader.loadLibrary(shortName)
        }
    }

    internal class Store(
        private val rootDirProvider: () -> File,
        private val loader: LoaderBackend,
        private val extractToDir: (
            assets: AssetManager,
            assetPath: String,
            destDir: File,
            maxWindowLog: Int,
        ) -> List<String>,
    ) {
        private val bundleLocks = ConcurrentHashMap<String, Any>()

        @Throws(IOException::class)
        fun mount(
            assets: AssetManager,
            bundleId: String,
            version: String,
            assetPath: String,
            requiredFiles: Collection<String>,
            maxWindowLog: Int = ZstdTarExtractor.DEFAULT_MAX_WINDOW_LOG,
        ): Mounted {
            validateSegment(bundleId, "bundleId")
            validateSegment(version, "version")
            require(assetPath.isNotBlank()) { "assetPath must not be blank" }
            require(requiredFiles.isNotEmpty()) { "requiredFiles must not be empty" }
            val normalizedRequired = requiredFiles.map { name ->
                validateFileName(name)
                name
            }.distinct()

            val versionDir = ensureExtracted(
                assets = assets,
                bundleId = bundleId,
                version = version,
                assetPath = assetPath,
                requiredFiles = normalizedRequired,
                maxWindowLog = maxWindowLog,
            )
            loader.ensureMounted(versionDir)
            return Mounted(directory = versionDir, loadShortName = loader::loadLibrary)
        }

        @Throws(IOException::class)
        private fun ensureExtracted(
            assets: AssetManager,
            bundleId: String,
            version: String,
            assetPath: String,
            requiredFiles: List<String>,
            maxWindowLog: Int,
        ): File {
            val inProcessLock = bundleLocks.computeIfAbsent(bundleId) { Any() }
            synchronized(inProcessLock) {
                val rootDir = rootDirProvider()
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
                        reextract(
                            assets = assets,
                            bundleRoot = bundleRoot,
                            versionDir = versionDir,
                            version = version,
                            assetPath = assetPath,
                            requiredFiles = requiredFiles,
                            maxWindowLog = maxWindowLog,
                        )
                        return versionDir
                    }
                }
            }
        }

        @Throws(IOException::class)
        private fun reextract(
            assets: AssetManager,
            bundleRoot: File,
            versionDir: File,
            version: String,
            assetPath: String,
            requiredFiles: List<String>,
            maxWindowLog: Int,
        ) {
            // Invalidate readiness first so a SIGKILL mid-extraction never leaves a stale marker.
            AtomicFile(File(versionDir, READY_MARKER)).delete()
            pruneStaleSiblings(bundleRoot, keepName = version)
            clearDirectoryContents(versionDir)
            ensureDirectory(versionDir)

            val extracted = extractToDir(assets, assetPath, versionDir, maxWindowLog)
            if (extracted.isEmpty()) {
                throw IOException("Bundle archive $assetPath contained no extracted files")
            }

            val missingOrWritable = requiredFiles.filterNot { isIntactReadOnlyFile(versionDir, it) }
            if (missingOrWritable.isNotEmpty()) {
                throw IOException(
                    "Incomplete or writable bundle extraction from $assetPath in " +
                        "${versionDir.absolutePath}: $missingOrWritable",
                )
            }
            writeReadyMarker(versionDir, version)
        }
    }

    internal val defaultLoaderBackend: LoaderBackend = SoLoaderBackend

    private val defaultStore = Store(
        rootDirProvider = { File(AppGlobals.application.noBackupFilesDir, ROOT_DIR_NAME) },
        loader = defaultLoaderBackend,
        extractToDir = { assets, assetPath, destDir, maxWindowLog ->
            ZstdTarExtractor.extractAsset(
                assets = assets,
                assetPath = assetPath,
                destDir = destDir,
                allowedNames = emptySet(),
                maxWindowLog = maxWindowLog,
                readOnly = true,
            )
        },
    )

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
    ): Mounted = defaultStore.mount(
        assets = assets,
        bundleId = bundleId,
        version = version,
        assetPath = assetPath,
        requiredFiles = requiredFiles,
        maxWindowLog = maxWindowLog,
    )

    private fun validateSegment(value: String, label: String) {
        require(value.isNotEmpty() && SAFE_SEGMENT_REGEX.matches(value)) {
            "Invalid $label segment: '$value'"
        }
    }

    private fun validateFileName(name: String) {
        require(
            name.isNotEmpty() &&
                name != "." &&
                name != ".." &&
                name != READY_MARKER &&
                name != READY_MARKER_NEW &&
                name != READY_MARKER_BACKUP &&
                '/' !in name &&
                '\\' !in name &&
                '\u0000' !in name,
        ) {
            "Unsafe bundle filename: '$name'"
        }
    }

    private fun validateShortName(shortName: String) {
        require(
            shortName.isNotBlank() &&
                '/' !in shortName &&
                '\\' !in shortName &&
                '\u0000' !in shortName &&
                !shortName.endsWith(".so"),
        ) {
            "Expected library short name without path or .so suffix, got '$shortName'"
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
        requiredFiles: List<String>,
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
        return runCatching {
            AtomicFile(marker).readFully().decodeToString().trim()
        }.getOrNull()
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
        val children = bundleRoot.listFiles() ?: return
        for (child in children) {
            if (child.name != keepName) {
                child.deleteRecursively()
            }
        }
    }

    private fun clearDirectoryContents(dir: File) {
        val children = dir.listFiles() ?: return
        for (child in children) {
            child.deleteRecursively()
        }
    }
}
