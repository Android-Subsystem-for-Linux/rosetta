package com.github.asl.sys.graphics

import android.content.Context
import com.github.asl.foundation.os.ProcessContext
import java.io.File
import java.io.IOException
import java.util.zip.ZipFile

/**
 * Probes installed optional Vulkan driver feature splits (`graphics_turnip`, `graphics_panvk`,
 * `graphics_radv`) directly from native library directories and split APKs (including AAB per-ABI
 * config splits), without requiring Kotlin SPI classes in those pure-native splits.
 */
object VulkanDriverSplitProbe {
    private const val NATIVE_LIB_ABI = "arm64-v8a"

    private val SPLIT_LIBRARIES: Map<String, List<String>> = mapOf(
        "graphics_turnip" to listOf("libvulkan_freedreno.so"),
        "graphics_panvk" to listOf(
            "libvulkan_panfrost.so",
            "libvulkan_panfrost_bifrost.so",
        ),
        "graphics_radv" to listOf("libvulkan_radeon.so"),
    )

    /**
     * Resolves [libraryName] inside [nativeLibraryDir] or any split APK belonging to [splitName]
     * (direct split APK or `<splitName>.config.*` AAB ABI split).
     */
    fun resolveSplitLibraryPath(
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

    /** Returns the subset of built-in Vulkan driver split names whose libraries are installed. */
    fun installedSplitNames(
        nativeLibraryDir: String?,
        splitNames: Array<String>?,
        splitSourceDirs: Array<String>?,
    ): Set<String> = buildSet {
        for ((splitName, libraries) in SPLIT_LIBRARIES) {
            val allPresent = libraries.all { libraryName ->
                resolveSplitLibraryPath(
                    splitName = splitName,
                    libraryName = libraryName,
                    nativeLibraryDir = nativeLibraryDir,
                    splitNames = splitNames,
                    splitSourceDirs = splitSourceDirs,
                ) != null
            }
            if (allPresent) add(splitName)
        }
    }

    /** Probes installed built-in Vulkan driver splits for the live [context] application info. */
    fun installedSplitNames(context: Context): Set<String> {
        val appInfo = ProcessContext.liveApplicationInfo(context) ?: context.applicationInfo
        return installedSplitNames(
            nativeLibraryDir = appInfo.nativeLibraryDir,
            splitNames = appInfo.splitNames,
            splitSourceDirs = appInfo.splitSourceDirs,
        )
    }
}
