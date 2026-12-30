package com.github.asl.rosetta.dashboard

import android.content.pm.ApplicationInfo
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.pm.PackageInfoCompat
import com.github.asl.container.ContainerDriverRegistry
import com.github.asl.dashboard.proto.AppInstallMode
import com.github.asl.dashboard.proto.AppPackageInfo
import com.github.asl.dashboard.proto.FeatureModuleStatus
import com.github.asl.dashboard.proto.InstalledSplitApk
import com.github.asl.dashboard.proto.SplitApkCategory
import com.github.asl.foundation.os.ProcessContext
import com.github.asl.foundation.split.ApkServiceLoader
import com.github.asl.sys.graphics.VulkanDriverSplitProbe
import com.github.asl.sys.inference.backend.InferenceBackendProvider
import java.io.File
import java.io.FileNotFoundException

/** Inspects live APK/Split installation state and reports it as [AppPackageInfo]. */
object InstalledSplitsInspector {
    /** Single installed split APK entry with its resolved file size. */
    internal data class SplitEntry(val name: String, val sizeBytes: Long)

    private const val CONFIG_PREFIX = "config."
    private const val FEATURE_CONFIG_MARKER = ".config."
    private const val DEVTOOLS_ASSET_PATH = "host/devtools"

    val FEATURE_MODULE_IDS: List<String> = listOf(
        "graphics",
        "graphics_turnip",
        "graphics_panvk",
        "graphics_radv",
        "audio",
        "codec",
        "camera",
        "bluetooth",
        "inference",
        "inference_qnn",
        "inference_neuropilot",
        "tpm",
        "devtools",
    )

    private val FEATURE_MODULE_ID_SET: Set<String> = FEATURE_MODULE_IDS.toSet()

    private val ABI_CONFIGS: Set<String> = setOf(
        "arm64_v8a",
        "armeabi_v7a",
        "x86_64",
        "x86",
    )

    private val DENSITY_CONFIGS: Set<String> = setOf(
        "ldpi",
        "mdpi",
        "tvdpi",
        "hdpi",
        "xhdpi",
        "xxhdpi",
        "xxxhdpi",
    )

    private val LANGUAGE_CONFIG_REGEX = Regex("^[a-z]{2,3}(?:_(?:[A-Za-z]{2}|[0-9]{3}))?$")

    /** Reads live package metadata and SPI availability for the current app process. */
    fun inspect(): AppPackageInfo {
        val app = ProcessContext.application
        val appInfo = checkNotNull(ProcessContext.liveApplicationInfo(app)) {
            "ApplicationInfo is unavailable for ${app.packageName}"
        }
        val sourceDir = checkNotNull(appInfo.sourceDir) {
            "ApplicationInfo.sourceDir is null for ${appInfo.packageName}"
        }
        val packageInfo = loadPackageInfo(app.packageManager, appInfo.packageName)
        val splitNames = appInfo.splitNames.orEmpty()
        val splitDirs = appInfo.splitSourceDirs.orEmpty()
        require(splitNames.size == splitDirs.size) {
            "Mismatched splitNames (${splitNames.size}) and splitSourceDirs (${splitDirs.size})"
        }
        val splits = splitNames.indices.map { index ->
            SplitEntry(
                name = splitNames[index],
                sizeBytes = File(splitDirs[index]).length(),
            )
        }
        return inspect(
            packageName = appInfo.packageName,
            versionName = packageInfo.versionName.orEmpty(),
            versionCode = PackageInfoCompat.getLongVersionCode(packageInfo),
            baseApkSizeBytes = File(sourceDir).length(),
            splits = splits,
            discoveredFeatureIds = discoverInstalledFeatureIds(appInfo),
        )
    }

    /** Pure JVM package inspection logic operating on injected metadata and SPI IDs. */
    internal fun inspect(
        packageName: String,
        versionName: String,
        versionCode: Long,
        baseApkSizeBytes: Long,
        splits: List<SplitEntry>,
        discoveredFeatureIds: Set<String>,
    ): AppPackageInfo {
        val isSplitMode = splits.isNotEmpty()
        val installMode = if (isSplitMode) {
            AppInstallMode.APP_INSTALL_MODE_SPLIT
        } else {
            AppInstallMode.APP_INSTALL_MODE_MONOLITHIC
        }
        val splitApks = splits.map { split ->
            InstalledSplitApk.newBuilder()
                .setName(split.name)
                .setCategory(categorizeSplit(split.name))
                .setSizeBytes(split.sizeBytes)
                .build()
        }
        val splitNameSet = splits.mapTo(HashSet(splits.size)) { it.name }
        val featureModules = FEATURE_MODULE_IDS.map { id ->
            val installed = if (isSplitMode) {
                id in splitNameSet && id in discoveredFeatureIds
            } else {
                id in discoveredFeatureIds
            }
            val splitSizeBytes = if (isSplitMode) {
                val configPrefix = "$id$FEATURE_CONFIG_MARKER"
                splits.sumOf { split ->
                    if (split.name == id || split.name.startsWith(configPrefix)) {
                        split.sizeBytes
                    } else {
                        0L
                    }
                }
            } else {
                0L
            }
            FeatureModuleStatus.newBuilder()
                .setId(id)
                .setInstalled(installed)
                .setBundledInBase(!isSplitMode && installed)
                .setSplitSizeBytes(splitSizeBytes)
                .build()
        }
        val totalApkSizeBytes = baseApkSizeBytes + splits.sumOf { it.sizeBytes }
        return AppPackageInfo.newBuilder()
            .setPackageName(packageName)
            .setVersionName(versionName)
            .setVersionCode(versionCode)
            .setInstallMode(installMode)
            .setBaseApkSizeBytes(baseApkSizeBytes)
            .setTotalApkSizeBytes(totalApkSizeBytes)
            .addAllSplitApks(splitApks)
            .addAllFeatureModules(featureModules)
            .build()
    }

    /** Classifies a split APK name into feature, ABI, density, language, or other. */
    internal fun categorizeSplit(splitName: String): SplitApkCategory {
        if (splitName in FEATURE_MODULE_ID_SET) {
            return SplitApkCategory.SPLIT_APK_CATEGORY_FEATURE
        }
        val suffix = configSuffixOf(splitName)
            ?: return SplitApkCategory.SPLIT_APK_CATEGORY_OTHER
        return when {
            suffix in ABI_CONFIGS -> SplitApkCategory.SPLIT_APK_CATEGORY_ABI
            suffix in DENSITY_CONFIGS -> SplitApkCategory.SPLIT_APK_CATEGORY_DENSITY
            LANGUAGE_CONFIG_REGEX.matches(suffix) -> SplitApkCategory.SPLIT_APK_CATEGORY_LANGUAGE
            else -> SplitApkCategory.SPLIT_APK_CATEGORY_OTHER
        }
    }

    private fun configSuffixOf(splitName: String): String? {
        if (splitName.startsWith(CONFIG_PREFIX)) {
            return splitName.removePrefix(CONFIG_PREFIX)
        }
        val markerIndex = splitName.indexOf(FEATURE_CONFIG_MARKER)
        if (markerIndex <= 0) return null
        val owner = splitName.substring(0, markerIndex)
        return if (owner in FEATURE_MODULE_ID_SET) {
            splitName.substring(markerIndex + FEATURE_CONFIG_MARKER.length)
        } else {
            null
        }
    }

    private fun loadPackageInfo(packageManager: PackageManager, packageName: String): PackageInfo =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            packageManager.getPackageInfo(packageName, PackageManager.PackageInfoFlags.of(0))
        } else {
            @Suppress("DEPRECATION")
            packageManager.getPackageInfo(packageName, 0)
        }

    private fun discoverInstalledFeatureIds(appInfo: ApplicationInfo): Set<String> = buildSet {
        for (id in ContainerDriverRegistry.discover().installedIds()) {
            if (id in FEATURE_MODULE_ID_SET) add(id)
        }
        for (splitName in VulkanDriverSplitProbe.installedSplitNames(
            nativeLibraryDir = appInfo.nativeLibraryDir,
            splitNames = appInfo.splitNames,
            splitSourceDirs = appInfo.splitSourceDirs,
        )) {
            if (splitName in FEATURE_MODULE_ID_SET) add(splitName)
        }
        for (provider in ApkServiceLoader.load(InferenceBackendProvider::class.java)) {
            when (provider.id) {
                "qnn" -> add("inference_qnn")
                "neuropilot" -> add("inference_neuropilot")
            }
        }
        if (hasHostDevtoolsAsset()) {
            add("devtools")
        }
    }

    private fun hasHostDevtoolsAsset(): Boolean = try {
        ProcessContext.openAssetFd(DEVTOOLS_ASSET_PATH).use { true }
    } catch (_: FileNotFoundException) {
        false
    }
}
