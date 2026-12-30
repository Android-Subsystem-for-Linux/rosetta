package com.github.asl.sys.graphics

import android.content.Context
import android.os.Build
import android.system.Os
import android.system.OsConstants
import com.github.asl.foundation.io.Elf64Inspector
import com.github.asl.foundation.io.HexIds
import com.github.asl.foundation.io.writeAtomic0600
import com.github.asl.foundation.os.DeviceSocInfo
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.ApkServiceLoader
import java.io.File
import java.io.IOException
import java.nio.channels.FileChannel
import java.nio.file.AtomicMoveNotSupportedException
import java.nio.file.Files
import java.nio.file.StandardCopyOption
import java.nio.file.StandardOpenOption
import java.util.concurrent.ConcurrentHashMap
import java.util.zip.ZipFile
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

/**
 * Persistent cross-process registry and import coordinator for built-in and custom Vulkan drivers.
 *
 * Stores metadata and custom driver payloads under `<noBackupFilesDir>/vulkan-drivers/`.
 */
class VulkanDriverStore internal constructor(
    private val rootDir: File,
    private val deviceApiLevel: Int,
    private val systemPageSize: Long,
    private val deviceSocProvider: () -> String,
    private val buildFingerprint: String,
    private val gpuProbeProvider: () -> HostGpuProbe.GpuIdentity?,
    private val elfInspector: (File, List<String>) -> Elf64Inspector.SharedLibraryInfo,
    private val installedSplitsProvider: () -> Set<String>,
    private val builtinDriverPathResolver: (VulkanDriverCatalog.BuiltinSpec) -> String?,
    private val atomicWriter: (File, ByteArray) -> Unit = { file, bytes ->
        writeAtomic0600(file, bytes, privateParent = true)
    },
    private val nowEpochMs: () -> Long = { System.currentTimeMillis() },
) {
    @Serializable
    data class CustomDriverRecord(
        val id: String,
        val name: String,
        val version: String,
        val vendor: String,
        val license: String,
        val description: String,
        val libraryName: String,
        val sizeBytes: Long,
        val pageAligned16K: Boolean,
        val minApi: Int = VulkanDriverCatalog.DEFAULT_MIN_API,
        val importedAtEpochMs: Long = 0L,
    )

    data class DriverOption(
        val id: String,
        val kind: VulkanDriverCatalog.Kind,
        val name: String,
        val version: String,
        val vendor: String,
        val license: String,
        val description: String,
        val libraryName: String,
        val sizeBytes: Long,
        val installed: Boolean,
        val recommended: Boolean,
        val pageAligned16K: Boolean,
        val minApi: Int,
        val splitName: String,
    )

    data class DriverCatalogState(
        val defaultDriverId: String,
        val deviceSoc: String,
        val deviceApiLevel: Int,
        val drivers: List<DriverOption>,
    )

    @Serializable
    internal data class CachedGpuProbe(
        val buildFingerprint: String,
        val vendor: String,
        val renderer: String,
    )

    @Serializable
    private data class PersistedState(
        val defaultDriverId: String = VulkanDriverCatalog.SYSTEM_ID,
        val customDrivers: List<CustomDriverRecord> = emptyList(),
        val gpuProbe: CachedGpuProbe? = null,
    )

    private val stateFile: File = File(rootDir, STATE_FILE_NAME)
    private val lockFile: File = File(rootDir, LOCK_FILE_NAME)
    private val customDir: File = File(rootDir, CUSTOM_DIR_NAME)
    private val stagingRoot: File = File(rootDir, STAGING_DIR_NAME)

    /** Returns the current catalog state, pruning missing custom drivers and refreshing GPU cache. */
    fun listState(): DriverCatalogState = withStoreLock {
        val (pruned, prunedChanged) = pruneMissingCustomDrivers(readPersistedState())
        val (state, probeChanged) = ensureGpuProbeCached(pruned)
        if (prunedChanged || probeChanged) {
            writePersistedState(state)
        }
        buildCatalogState(state)
    }

    /**
     * Persists GPU identity probed by an isolated `:graphics` process, invalidated automatically
     * whenever [Build.FINGERPRINT] changes.
     */
    fun recordGpuProbe(vendor: String, renderer: String) {
        val trimmedVendor = vendor.trim()
        val trimmedRenderer = renderer.trim()
        if (trimmedVendor.isEmpty() && trimmedRenderer.isEmpty()) return
        withStoreLock {
            val state = readPersistedState()
            val next = CachedGpuProbe(
                buildFingerprint = buildFingerprint,
                vendor = trimmedVendor,
                renderer = trimmedRenderer,
            )
            if (state.gpuProbe != next) {
                writePersistedState(state.copy(gpuProbe = next))
            }
        }
    }

    /** Updates the global default driver ID after verifying existence and minimum Android API. */
    fun setDefaultDriver(driverId: String): DriverCatalogState = withStoreLock {
        val (pruned, _) = pruneMissingCustomDrivers(readPersistedState())
        val (state, _) = ensureGpuProbeCached(pruned)
        validateSelectableDriver(driverId, state)
        val updated = state.copy(defaultDriverId = driverId)
        writePersistedState(updated)
        buildCatalogState(updated)
    }

    /**
     * Validates and imports a custom Vulkan driver package (`.zip`/`.adpkg`) or raw ELF64 `.so`.
     *
     * Rejects malformed archives, symlinks, oversized payloads, missing ICD exports, and non-16 KB
     * aligned libraries on 16 KB page-size devices. Cleans up staging files on any error.
     */
    fun importFromFile(tempFile: File, displayName: String): CustomDriverRecord {
        ensureDirectory(stagingRoot)
        val stagingDir = Files.createTempDirectory(stagingRoot.toPath(), "import-").toFile()
        var committed = false
        try {
            val staged = VulkanDriverPackageReader.stage(tempFile, stagingDir, displayName)
            val primarySo = File(stagingDir, staged.libraryName)
            val elfInfo = validatePrimaryElf(primarySo)
            val hex16 = HexIds.sha256Hex16(primarySo)
            val record = buildCustomRecord(hex16, staged, elfInfo, displayName)
            withStoreLock {
                installStagedDriver(hex16, stagingDir, record)
                committed = true
            }
            return record
        } finally {
            if (!committed) {
                stagingDir.deleteRecursively()
            }
        }
    }

    /** Deletes an imported custom driver (`custom:<hex16>`) and resets default if it matched. */
    fun deleteCustomDriver(driverId: String): DriverCatalogState {
        require(VulkanDriverCatalog.isValidCustomId(driverId)) {
            "Invalid custom Vulkan driver ID: '$driverId' (expected 'custom:<hex16>')"
        }
        val hex16 = driverId.removePrefix(VulkanDriverCatalog.CUSTOM_PREFIX)
        return withStoreLock {
            val (state, _) = pruneMissingCustomDrivers(readPersistedState())
            val dir = File(customDir, hex16)
            if (dir.exists() && !dir.deleteRecursively()) {
                throw IOException("Failed to remove custom Vulkan driver directory: ${dir.path}")
            }
            val remaining = state.customDrivers.filterNot { it.id == driverId }
            val nextDefault = if (state.defaultDriverId == driverId) {
                VulkanDriverCatalog.SYSTEM_ID
            } else {
                state.defaultDriverId
            }
            val updated = state.copy(defaultDriverId = nextDefault, customDrivers = remaining)
            writePersistedState(updated)
            buildCatalogState(updated)
        }
    }

    /**
     * Resolves an explicit container driver spec (or global default when null) to a regular `.so`
     * path or `<splitApkPath>!/lib/arm64-v8a/<lib>` entry path for `libadrenotools`, or `null`
     * when using the Android system Vulkan driver.
     */
    fun resolveForLaunch(explicitSpec: String?): String? {
        val effective = explicitSpec ?: withStoreLock { readPersistedState().defaultDriverId }
        return when {
            effective == VulkanDriverCatalog.SYSTEM_ID -> null
            effective.startsWith(VulkanDriverCatalog.BUILTIN_PREFIX) -> resolveBuiltin(effective)
            effective.startsWith(VulkanDriverCatalog.CUSTOM_PREFIX) -> resolveCustom(effective)
            VulkanDriverCatalog.isValidAbsoluteFilePath(effective) -> resolveAbsolutePath(effective)
            else -> throw IllegalArgumentException("Invalid Vulkan driver spec: '$effective'")
        }
    }

    private fun resolveBuiltin(specId: String): String {
        val spec = VulkanDriverCatalog.findBuiltin(specId)
            ?: throw IllegalArgumentException("Unknown built-in Vulkan driver: '$specId'")
        if (spec.splitName !in installedSplitsProvider()) {
            throw IllegalStateException(
                "Built-in Vulkan driver '${spec.id}' is not installed " +
                    "(missing feature split '${spec.splitName}')",
            )
        }
        if (deviceApiLevel < spec.minApi) {
            throw IllegalStateException(
                "Built-in Vulkan driver '${spec.id}' requires Android API ${spec.minApi}+ " +
                    "(device is API $deviceApiLevel)",
            )
        }
        return builtinDriverPathResolver(spec) ?: throw IllegalStateException(
            "Built-in Vulkan driver '${spec.id}' library '${spec.libraryName}' not found " +
                "in installed feature split '${spec.splitName}'",
        )
    }

    private fun resolveCustom(driverId: String): String {
        require(VulkanDriverCatalog.isValidCustomId(driverId)) {
            "Invalid custom Vulkan driver ID: '$driverId'"
        }
        val record = withStoreLock {
            readPersistedState().customDrivers.firstOrNull { it.id == driverId }
        } ?: throw IllegalStateException("Custom Vulkan driver not found: '$driverId'")
        if (deviceApiLevel < record.minApi) {
            throw IllegalStateException(
                "Custom Vulkan driver '${record.id}' requires Android API ${record.minApi}+ " +
                    "(device is API $deviceApiLevel)",
            )
        }
        val driverFile = customLibraryFile(record)
        if (!driverFile.isFile || driverFile.length() <= 0L) {
            throw IllegalStateException(
                "Custom Vulkan driver file missing or empty: ${driverFile.absolutePath}",
            )
        }
        return driverFile.absolutePath
    }

    private fun resolveAbsolutePath(path: String): String {
        val file = File(path)
        if (!file.isFile || file.length() <= 0L) {
            throw IllegalStateException("Explicit Vulkan driver file missing or empty: '$path'")
        }
        return path
    }

    private fun validateSelectableDriver(driverId: String, state: PersistedState) {
        when {
            driverId == VulkanDriverCatalog.SYSTEM_ID -> return

            driverId.startsWith(VulkanDriverCatalog.BUILTIN_PREFIX) -> {
                val spec = VulkanDriverCatalog.findBuiltin(driverId)
                    ?: throw IllegalArgumentException("Unknown built-in Vulkan driver: '$driverId'")
                if (spec.splitName !in installedSplitsProvider()) {
                    throw IllegalArgumentException(
                        "Driver '${spec.id}' is not installed " +
                            "(missing feature split '${spec.splitName}')",
                    )
                }
                if (deviceApiLevel < spec.minApi) {
                    throw IllegalArgumentException(
                        "Driver '${spec.id}' requires Android API ${spec.minApi}+ " +
                            "(device is API $deviceApiLevel)",
                    )
                }
            }

            driverId.startsWith(VulkanDriverCatalog.CUSTOM_PREFIX) -> {
                require(VulkanDriverCatalog.isValidCustomId(driverId)) {
                    "Invalid custom Vulkan driver ID: '$driverId'"
                }
                val record = state.customDrivers.firstOrNull { it.id == driverId }
                    ?: throw IllegalArgumentException("Custom Vulkan driver not found: '$driverId'")
                if (deviceApiLevel < record.minApi) {
                    throw IllegalArgumentException(
                        "Driver '${record.id}' requires Android API ${record.minApi}+ " +
                            "(device is API $deviceApiLevel)",
                    )
                }
            }

            else -> throw IllegalArgumentException("Invalid Vulkan driver ID: '$driverId'")
        }
    }

    private fun ensureGpuProbeCached(state: PersistedState): Pair<PersistedState, Boolean> {
        val cached = state.gpuProbe
        if (cached != null &&
            cached.buildFingerprint == buildFingerprint &&
            (cached.vendor.isNotEmpty() || cached.renderer.isNotEmpty())
        ) {
            return state to false
        }
        val probed = gpuProbeProvider() ?: return state to false
        val vendor = probed.vendor.trim()
        val renderer = probed.renderer.trim()
        if (vendor.isEmpty() && renderer.isEmpty()) return state to false
        val next = CachedGpuProbe(
            buildFingerprint = buildFingerprint,
            vendor = vendor,
            renderer = renderer,
        )
        return state.copy(gpuProbe = next) to (cached != next)
    }

    private fun buildCatalogState(state: PersistedState): DriverCatalogState {
        val recommendedId = state.gpuProbe
            ?.takeIf { it.buildFingerprint == buildFingerprint }
            ?.let { VulkanDriverCatalog.recommendedBuiltinId(it.vendor, it.renderer) }
        val installedSplits = installedSplitsProvider()
        val drivers = buildList {
            add(
                DriverOption(
                    id = VulkanDriverCatalog.SYSTEM_ID,
                    kind = VulkanDriverCatalog.Kind.SYSTEM,
                    name = "System Vulkan Driver",
                    version = "",
                    vendor = "System",
                    license = "",
                    description = "Default Android system Vulkan ICD",
                    libraryName = "",
                    sizeBytes = 0L,
                    installed = true,
                    recommended = false,
                    pageAligned16K = true,
                    minApi = VulkanDriverCatalog.DEFAULT_MIN_API,
                    splitName = "",
                ),
            )
            for (spec in VulkanDriverCatalog.BUILTINS) {
                add(
                    DriverOption(
                        id = spec.id,
                        kind = VulkanDriverCatalog.Kind.BUILTIN,
                        name = spec.name,
                        version = spec.version,
                        vendor = spec.vendor,
                        license = spec.license,
                        description = spec.description,
                        libraryName = spec.libraryName,
                        sizeBytes = spec.sizeBytes,
                        installed = spec.splitName in installedSplits,
                        recommended = spec.id == recommendedId,
                        pageAligned16K = spec.pageAligned16K,
                        minApi = spec.minApi,
                        splitName = spec.splitName,
                    ),
                )
            }
            for (record in state.customDrivers) {
                add(
                    DriverOption(
                        id = record.id,
                        kind = VulkanDriverCatalog.Kind.CUSTOM,
                        name = record.name,
                        version = record.version,
                        vendor = record.vendor,
                        license = record.license,
                        description = record.description,
                        libraryName = record.libraryName,
                        sizeBytes = record.sizeBytes,
                        installed = true,
                        recommended = false,
                        pageAligned16K = record.pageAligned16K,
                        minApi = record.minApi,
                        splitName = "",
                    ),
                )
            }
        }
        return DriverCatalogState(
            defaultDriverId = state.defaultDriverId,
            deviceSoc = deviceSocProvider(),
            deviceApiLevel = deviceApiLevel,
            drivers = drivers,
        )
    }

    private fun validatePrimaryElf(primarySo: File): Elf64Inspector.SharedLibraryInfo {
        val info = elfInspector(primarySo, VulkanDriverCatalog.ICD_EXPORT_CANDIDATES)
        if (info.missingExports.size >= VulkanDriverCatalog.ICD_EXPORT_CANDIDATES.size) {
            throw IllegalArgumentException(
                "Shared library '${primarySo.name}' exports none of " +
                    "${VulkanDriverCatalog.ICD_EXPORT_CANDIDATES}",
            )
        }
        if (systemPageSize >= PAGE_SIZE_16K && !info.is16KbAligned) {
            throw IllegalArgumentException(
                "Shared library '${primarySo.name}' is not 16 KB page-aligned " +
                    "(min PT_LOAD p_align=${info.minLoadAlign}, device page size=$systemPageSize)",
            )
        }
        return info
    }

    private fun buildCustomRecord(
        hex16: String,
        staged: VulkanDriverPackageReader.StagedDriver,
        elfInfo: Elf64Inspector.SharedLibraryInfo,
        displayName: String,
    ): CustomDriverRecord {
        val meta = staged.meta
        val name = meta?.name?.trim()?.takeIf { it.isNotEmpty() }
            ?: displayName.substringAfterLast('/').substringAfterLast('\\')
                .trim()
                .ifEmpty { staged.libraryName }
        val vendor = meta?.vendor?.trim()?.takeIf { it.isNotEmpty() }
            ?: meta?.author?.trim()?.takeIf { it.isNotEmpty() }
            ?: "Custom"
        val minApi = (meta?.minApi ?: VulkanDriverCatalog.DEFAULT_MIN_API)
            .coerceAtLeast(VulkanDriverCatalog.DEFAULT_MIN_API)
        return CustomDriverRecord(
            id = "${VulkanDriverCatalog.CUSTOM_PREFIX}$hex16",
            name = name,
            version = meta?.driverVersion?.trim().orEmpty(),
            vendor = vendor,
            license = "",
            description = meta?.description?.trim().orEmpty(),
            libraryName = staged.libraryName,
            sizeBytes = elfInfo.fileSize,
            pageAligned16K = elfInfo.is16KbAligned,
            minApi = minApi,
            importedAtEpochMs = nowEpochMs(),
        )
    }

    private fun installStagedDriver(hex16: String, stagingDir: File, record: CustomDriverRecord) {
        ensureDirectory(customDir)
        val (state, _) = pruneMissingCustomDrivers(readPersistedState())
        val targetDir = File(customDir, hex16)
        val backupDir = if (targetDir.exists()) {
            File(customDir, ".backup-$hex16-${System.nanoTime()}")
        } else {
            null
        }
        if (backupDir != null) {
            moveDirectory(targetDir, backupDir)
        }
        try {
            moveDirectory(stagingDir, targetDir)
            val updatedDrivers = state.customDrivers.filterNot { it.id == record.id } + record
            writePersistedState(state.copy(customDrivers = updatedDrivers))
        } catch (error: Throwable) {
            if (targetDir.exists()) targetDir.deleteRecursively()
            if (backupDir != null && backupDir.exists()) {
                moveDirectory(backupDir, targetDir)
            }
            throw error
        }
        backupDir?.deleteRecursively()
    }

    private fun pruneMissingCustomDrivers(state: PersistedState): Pair<PersistedState, Boolean> {
        val kept = state.customDrivers.filter { record ->
            VulkanDriverCatalog.isValidCustomId(record.id) &&
                VulkanDriverPackageReader.isSafeName(record.libraryName) &&
                customLibraryFile(record).let { it.isFile && it.length() > 0L }
        }
        val nextDefault = if (
            state.defaultDriverId.startsWith(VulkanDriverCatalog.CUSTOM_PREFIX) &&
            kept.none { it.id == state.defaultDriverId }
        ) {
            VulkanDriverCatalog.SYSTEM_ID
        } else {
            state.defaultDriverId
        }
        val updated = state.copy(defaultDriverId = nextDefault, customDrivers = kept)
        return updated to (updated != state)
    }

    private fun customLibraryFile(record: CustomDriverRecord): File {
        val hex16 = record.id.removePrefix(VulkanDriverCatalog.CUSTOM_PREFIX)
        return File(File(customDir, hex16), record.libraryName)
    }

    private fun readPersistedState(): PersistedState {
        if (!stateFile.isFile) return PersistedState()
        val raw = stateFile.readText(Charsets.UTF_8)
        return try {
            JSON.decodeFromString<PersistedState>(raw)
        } catch (error: Exception) {
            throw IOException("Corrupt Vulkan driver state file ${stateFile.path}", error)
        }
    }

    private fun writePersistedState(state: PersistedState) {
        val bytes = JSON.encodeToString(state).encodeToByteArray()
        atomicWriter(stateFile, bytes)
    }

    private fun <T> withStoreLock(block: () -> T): T {
        val lockKey = rootDir.canonicalPath
        val inProcessLock = STORE_LOCKS.computeIfAbsent(lockKey) { Any() }
        synchronized(inProcessLock) {
            ensureDirectory(rootDir)
            FileChannel.open(
                lockFile.toPath(),
                StandardOpenOption.CREATE,
                StandardOpenOption.WRITE,
            ).use { channel ->
                channel.lock().use { _ ->
                    return block()
                }
            }
        }
    }

    companion object {
        private const val ROOT_DIR_NAME = "vulkan-drivers"
        private const val STATE_FILE_NAME = "state.json"
        private const val LOCK_FILE_NAME = ".lock"
        private const val CUSTOM_DIR_NAME = "custom"
        private const val STAGING_DIR_NAME = ".staging"
        private const val NATIVE_LIB_ABI = "arm64-v8a"
        private const val PAGE_SIZE_16K = 16_384L

        private val STORE_LOCKS = ConcurrentHashMap<String, Any>()
        private val JSON = Json { ignoreUnknownKeys = true }

        /** Returns the production store backed by `<noBackupFilesDir>/vulkan-drivers/`. */
        fun default(context: Context = ProcessContext.application): VulkanDriverStore {
            val rootDir = File(context.noBackupFilesDir, ROOT_DIR_NAME)
            return VulkanDriverStore(
                rootDir = rootDir,
                deviceApiLevel = Build.VERSION.SDK_INT,
                systemPageSize = Os.sysconf(OsConstants._SC_PAGESIZE),
                deviceSocProvider = { DeviceSocInfo.socModel() },
                buildFingerprint = Build.FINGERPRINT.orEmpty(),
                gpuProbeProvider = { HostGpuProbe.probeGlesIdentity() },
                elfInspector = { file, requiredExports ->
                    Elf64Inspector.inspectSharedLibrary(file, requiredExports)
                },
                installedSplitsProvider = {
                    ApkServiceLoader.load(VulkanDriverSplitProvider::class.java)
                        .mapTo(HashSet()) { it.splitName }
                },
                builtinDriverPathResolver = { spec ->
                    val appInfo = ProcessContext.liveApplicationInfo(context)
                        ?: context.applicationInfo
                    resolveSplitLibraryPath(
                        splitName = spec.splitName,
                        libraryName = spec.libraryName,
                        nativeLibraryDir = appInfo.nativeLibraryDir,
                        splitNames = appInfo.splitNames,
                        splitSourceDirs = appInfo.splitSourceDirs,
                    )
                },
            )
        }

        internal fun resolveSplitLibraryPath(
            splitName: String,
            libraryName: String,
            nativeLibraryDir: String?,
            splitNames: Array<String>?,
            splitSourceDirs: Array<String>?,
        ): String? {
            if (!nativeLibraryDir.isNullOrEmpty()) {
                val extracted = File(nativeLibraryDir, libraryName)
                if (extracted.isFile && extracted.length() > 0L) {
                    return extracted.absolutePath
                }
            }
            val names = splitNames ?: return null
            val dirs = splitSourceDirs ?: return null
            if (names.size != dirs.size) return null
            val entryPath = "lib/$NATIVE_LIB_ABI/$libraryName"
            val configPrefix = "$splitName.config."
            for (index in names.indices) {
                val name = names[index]
                if (name != splitName && !name.startsWith(configPrefix)) continue
                val apkPath = dirs[index]
                if (apkPath.isEmpty()) continue
                val hasEntry = try {
                    ZipFile(apkPath).use { zip ->
                        val entry = zip.getEntry(entryPath)
                        entry != null && entry.size > 0L
                    }
                } catch (_: IOException) {
                    false
                }
                if (hasEntry) {
                    return "$apkPath!/$entryPath"
                }
            }
            return null
        }

        private fun moveDirectory(source: File, target: File) {
            try {
                Files.move(
                    source.toPath(),
                    target.toPath(),
                    StandardCopyOption.ATOMIC_MOVE,
                )
            } catch (_: AtomicMoveNotSupportedException) {
                Files.move(source.toPath(), target.toPath())
            }
        }

        private fun ensureDirectory(dir: File) {
            if (dir.isDirectory) return
            if (!dir.mkdirs() && !dir.isDirectory) {
                throw IOException("Failed to create directory: ${dir.absolutePath}")
            }
        }
    }
}
