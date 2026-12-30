package com.github.asl.sys.graphics

import java.util.Locale

/** Built-in Vulkan driver metadata, spec validation, and GPU-probed driver recommendations. */
object VulkanDriverCatalog {
    const val SYSTEM_ID = "system"
    const val BUILTIN_PREFIX = "builtin:"
    const val CUSTOM_PREFIX = "custom:"
    const val DEFAULT_MIN_API = 29
    const val MAX_IMPORT_BYTES = 128L * 1024 * 1024
    const val MAX_ZIP_ENTRIES = 16

    /**
     * Candidate ICD entry symbols accepted when inspecting Vulkan driver shared libraries.
     * Turnip exports `HMI`, whereas PanVK and RADV Xclipse export both
     * `vk_icdGetInstanceProcAddr` and `HMI`; at least one must be exported.
     */
    val ICD_EXPORT_CANDIDATES: List<String> = listOf("vk_icdGetInstanceProcAddr", "HMI")

    enum class Kind {
        SYSTEM,
        BUILTIN,
        CUSTOM,
    }

    data class BuiltinSpec(
        val id: String,
        val splitName: String,
        val libraryName: String,
        val name: String,
        val version: String,
        val vendor: String,
        val license: String,
        val description: String,
        val minApi: Int,
        val sizeBytes: Long,
        val pageAligned16K: Boolean,
    )

    private fun manifestSizeBytes(key: String): Long =
        requireNotNull(VulkanDriverSizeManifest.SIZES[key]) {
            "Missing build-time size manifest entry for Vulkan driver '$key'"
        }

    private fun manifestVersion(key: String): String =
        requireNotNull(VulkanDriverVersionManifest.VERSIONS[key]) {
            "Missing build-time version manifest entry for Vulkan driver '$key'"
        }

    val BUILTINS: List<BuiltinSpec> = listOf(
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}turnip",
            splitName = "graphics_turnip",
            libraryName = "libvulkan_freedreno.so",
            name = "Mesa Turnip (Adreno 6xx / 7xx / 8xx)",
            version = manifestVersion("turnip"),
            vendor = "Qualcomm (Mesa Turnip / faux123)",
            license = "MIT",
            description = "Open-source Freedreno Turnip Vulkan driver for Adreno 6xx/7xx/8xx GPUs",
            minApi = 30,
            sizeBytes = manifestSizeBytes("turnip"),
            pageAligned16K = true,
        ),
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}panvk",
            splitName = "graphics_panvk",
            libraryName = "libvulkan_panfrost.so",
            name = "Mesa PanVK (Arm Mali)",
            version = manifestVersion("panvk"),
            vendor = "Arm Mali (Mesa PanVK)",
            license = "MIT",
            description = "Open-source PanVK Vulkan driver for Arm Mali v6–v14 (mali_kbase) GPUs",
            minApi = 29,
            sizeBytes = manifestSizeBytes("panvk"),
            pageAligned16K = true,
        ),
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}panvk-bifrost",
            splitName = "graphics_panvk",
            libraryName = "libvulkan_panfrost_bifrost.so",
            name = "Mesa PanVK Bifrost (Arm Mali G76 / G72 / G52)",
            version = manifestVersion("panvk-bifrost"),
            vendor = "Arm Mali (Mesa PanVK / soulexit)",
            license = "MIT",
            description = "Open-source PanVK driver for Arm Mali Bifrost (mali_kbase JM) GPUs",
            minApi = 29,
            sizeBytes = manifestSizeBytes("panvk-bifrost"),
            pageAligned16K = true,
        ),
        BuiltinSpec(
            id = "${BUILTIN_PREFIX}radv-xclipse",
            splitName = "graphics_radv",
            libraryName = "libvulkan_radeon.so",
            name = "Mesa RADV (Exynos Xclipse)",
            version = manifestVersion("radv-xclipse"),
            vendor = "Samsung Exynos (Mesa RADV / JimVulkan)",
            license = "MIT",
            description = "Open-source RADV Vulkan driver for Samsung Exynos Xclipse (sgpu) GPUs",
            minApi = 30,
            sizeBytes = manifestSizeBytes("radv-xclipse"),
            pageAligned16K = true,
        ),
    )

    private val BUILTINS_BY_ID: Map<String, BuiltinSpec> = BUILTINS.associateBy { it.id }
    private val BUILTIN_ID_REGEX = Regex("^[a-z0-9][a-z0-9-]{0,63}$")
    private val CUSTOM_ID_HEX_REGEX = Regex("^[0-9a-f]{16}$")
    private val SOFTWARE_GPU_REGEX =
        Regex("""\b(?:SWIFTSHADER|LLVMPIPE|LAVAPIPE|SOFTPIPE|EMULATOR)\b""")
    private val ADRENO_REGEX = Regex("""\bADRENO\b""")
    private val LEGACY_ADRENO_REGEX = Regex("""\bADRENO(?:\s*\(TM\))?\s*[1-5]\d{2}\b""")
    private val XCLIPSE_REGEX = Regex("""\bXCLIPSE\b""")
    private val MALI_BIFROST_REGEX = Regex("""\bMALI[-\s]G(?:31|51|52|71|72|76)\b""")
    private val MALI_PANVK_REGEX = Regex("""\b(?:MALI[-\s]G\d|IMMORTALIS)""")

    fun findBuiltin(driverId: String): BuiltinSpec? = BUILTINS_BY_ID[driverId]

    /**
     * Validates a `dev.asl.graphics.vulkan-driver` spec matching Go's `validateVulkanDriverSpec`.
     */
    fun isValidSpec(spec: String): Boolean {
        if (spec.isEmpty() || spec.indexOf('\u0000') >= 0) return false
        if (spec == SYSTEM_ID) return true
        if (spec.startsWith(BUILTIN_PREFIX)) {
            return BUILTIN_ID_REGEX.matches(spec.removePrefix(BUILTIN_PREFIX))
        }
        if (spec.startsWith(CUSTOM_PREFIX)) {
            return CUSTOM_ID_HEX_REGEX.matches(spec.removePrefix(CUSTOM_PREFIX))
        }
        return isValidAbsoluteFilePath(spec)
    }

    fun isValidCustomId(driverId: String): Boolean = driverId.startsWith(CUSTOM_PREFIX) &&
        CUSTOM_ID_HEX_REGEX.matches(driverId.removePrefix(CUSTOM_PREFIX))

    fun isValidAbsoluteFilePath(path: String): Boolean {
        if (path.isEmpty() || path.indexOf('\u0000') >= 0) return false
        if (!path.startsWith('/') || path.endsWith('/')) return false
        val parts = path.split('/')
        if (parts.any { it == ".." }) return false
        val last = parts.last()
        return last.isNotEmpty() && last != "."
    }

    /**
     * Returns an advisory built-in driver ID from probed GPU identity (`GL_VENDOR` / `GL_RENDERER`),
     * or `null` when unrecognized, software-rendered, or unsupported (e.g. PowerVR on Tensor G5 /
     * MT6855, Maleoon on Kirin 9010). Recommendations are UI hints only and never restrict manual
     * driver selection.
     */
    fun recommendedBuiltinId(gpuVendor: String, gpuRenderer: String): String? {
        val combined = listOf(gpuVendor, gpuRenderer)
            .map { it.trim().uppercase(Locale.ROOT) }
            .filter { it.isNotEmpty() }
            .joinToString(" ")
        if (combined.isEmpty() || SOFTWARE_GPU_REGEX.containsMatchIn(combined)) return null
        return when {
            ADRENO_REGEX.containsMatchIn(combined) &&
                !LEGACY_ADRENO_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}turnip"

            XCLIPSE_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}radv-xclipse"

            MALI_BIFROST_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}panvk-bifrost"

            MALI_PANVK_REGEX.containsMatchIn(combined) -> "${BUILTIN_PREFIX}panvk"

            else -> null
        }
    }
}
